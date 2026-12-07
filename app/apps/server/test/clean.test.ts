import { expect, test } from "bun:test";
import * as fs from "node:fs";
import * as os from "node:os";
import * as nodePath from "node:path";

import {
  cleanFile,
  parseCleanDevice,
  parseCleanEncoder,
  parseCleanMethod,
  parseCustomRegionSpec,
  parseOverrideSpec,
  parseRangeSpec,
  parseTimeSpec,
  usedRanges,
} from "../src/clean.ts";
import "../src/clean_tools.ts";
import { regionsFromFile } from "../src/cli_clean.ts";
import { TOOLS } from "../src/mcp/registry.ts";
import type { Project } from "../src/model.ts";
import { isReal, native, useNative } from "../src/native/index.ts";
import * as tools from "../src/tools.ts";

test("clean option parsers match edit-clean CLI and MCP specs", () => {
  expect(parseCleanMethod("auto")).toBe("auto");
  expect(parseCleanMethod("blur")).toBe("smooth");
  expect(parseCleanMethod("off")).toBe("keep");
  expect(parseCleanMethod("tex")).toBe("texture");
  expect(parseCleanDevice("auto")).toBe("auto");
  expect(parseCleanDevice("gpu")).toBe("gpu");
  expect(parseCleanDevice("cpu")).toBe("cpu");
  expect(parseCleanEncoder("sw-x264")).toBe("sw-x264");
  expect(parseCleanEncoder("x264")).toBe("sw-x264");
  expect(parseCleanEncoder("nvenc")).toBe("hw-nvenc");
  expect(parseCleanEncoder("vt")).toBe("hw-videotoolbox");
  expect(parseTimeSpec("1:30.5")).toBe(90.5);
  expect(parseTimeSpec("end")).toBe(Number.POSITIVE_INFINITY);
  expect(parseOverrideSpec("logo1:math")).toEqual(["logo1", "math"]);
  expect(parseRangeSpec("subs1@0:48-0:55=smooth")).toEqual({
    start: 48,
    end: 55,
    selector: "subs1",
    method: "smooth",
  });
  expect(parseRangeSpec("0:50-0:55=keep")).toEqual({
    start: 50,
    end: 55,
    method: "keep",
  });
  expect(parseCustomRegionSpec("0.1,0.8,0.9,0.95@0:48-0:55=smooth")).toEqual({
    bbox: [0.1, 0.8, 0.9, 0.95],
    start: 48,
    end: 55,
    method: "smooth",
  });
  expect(parseCustomRegionSpec("0.1,0.1,0.2,0.18@1:02=track")).toEqual({
    bbox: [0.1, 0.1, 0.2, 0.18],
    start: 62,
    track: true,
  });
  expect(parseCustomRegionSpec("0.1,0.1,0.2,0.18@1:02-2:00=track")).toEqual({
    bbox: [0.1, 0.1, 0.2, 0.18],
    start: 62,
    end: 120,
    track: true,
  });
});

test("edit clean remove --add-file reads regions a line each or as JSON, and names the file and line of a bad one (#65)", () => {
  const dir = fs.mkdtempSync(nodePath.join(os.tmpdir(), "edit-add-file-"));
  try {
    const txt = nodePath.join(dir, "boxes.txt");
    fs.writeFileSync(txt, "# ARRESTFLIX logo, 2 s windows\n0.1,0.1,0.2,0.15@0:00-0:02\n\n0.12,0.1,0.22,0.15@0:02-0:04=smooth  # drifting right\n0.3,0.85,0.7,0.95\n");
    expect(regionsFromFile(txt)).toEqual([
      { bbox: [0.1, 0.1, 0.2, 0.15], start: 0, end: 2 },
      { bbox: [0.12, 0.1, 0.22, 0.15], start: 2, end: 4, method: "smooth" },
      { bbox: [0.3, 0.85, 0.7, 0.95] },
    ]);
    fs.writeFileSync(txt, "0.1,0.1,0.2,0.15@0:00-0:02\n# fine\n0.2,0.1,0.1,0.15@0:02-0:04\n");
    expect(() => regionsFromFile(txt)).toThrow(`${txt}:3: invalid box`);
    const json = nodePath.join(dir, "boxes.json");
    fs.writeFileSync(json, JSON.stringify(["0.1,0.1,0.2,0.15@1-2", { box: [0.3, 0.85, 0.7, 0.95], start: "0:48", end: 55, method: "texture", id: "subs" }, { bbox: [0, 0, 0.1, 0.1] }], null, 2));
    expect(regionsFromFile(json)).toEqual([
      { bbox: [0.1, 0.1, 0.2, 0.15], start: 1, end: 2 },
      { bbox: [0.3, 0.85, 0.7, 0.95], start: 48, end: 55, method: "texture", id: "subs" },
      { bbox: [0, 0, 0.1, 0.1] },
    ]);
    fs.writeFileSync(json, JSON.stringify([{ box: [0.1, 0.1, 0.2, 0.18], start: "1:02", kind: "track", id: "arrestflix" }]));
    expect(regionsFromFile(json)).toEqual([{ bbox: [0.1, 0.1, 0.2, 0.18], start: 62, track: true, id: "arrestflix" }]);
    fs.writeFileSync(json, '[\n  "0.1,0.1,0.2,0.15@1-2",\n  {"box": [0.3, 0.85, 0.7, 0.95],\n   "start": 5}\n]');
    expect(() => regionsFromFile(json)).toThrow(`${json}:3: needs both start and end`);
    fs.writeFileSync(txt, "# nothing yet\n\n");
    expect(() => regionsFromFile(txt)).toThrow(`${txt}: no regions`);
    expect(() => regionsFromFile(nodePath.join(dir, "missing.txt"))).toThrow("--add-file");
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("clean_detect and clean_footage are declared in MCP tools.json", () => {
  const names = new Set(TOOLS.map((t) => t.name));
  expect(names.has("clean_detect")).toBe(true);
  expect(names.has("clean_footage")).toBe(true);
});

test("chunked clean_video reuses untouched chunks when only one time range changes", async () => {
  const prevNative = useNative(null);
  const tmp = fs.mkdtempSync(nodePath.join(os.tmpdir(), "edit-clean-test-"));
  try {
    native();
    if (!isReal()) return;
    const input = nodePath.join(tmp, "sample.mp4");
    const out1 = nodePath.join(tmp, "clean1.mp4");
    const out2 = nodePath.join(tmp, "clean2.mp4");
    const workDir = nodePath.join(tmp, "work");

    // Generate a 10s 320x180 test clip with a bright box in the bottom middle (2 chunks at chunk_seconds=5).
    await tools.run([
      tools.ffmpeg(),
      "-y",
      "-hide_banner",
      "-loglevel",
      "error",
      "-f",
      "lavfi",
      "-i",
      "color=c=#384050:s=320x180:r=15:d=10",
      "-vf",
      "drawbox=x=60:y=120:w=200:h=26:color=white@1.0:t=fill",
      "-c:v",
      "libx264",
      "-preset",
      "ultrafast",
      "-pix_fmt",
      "yuv420p",
      input,
    ]);

    native().init({
      home: tmp,
      cacheDir: nodePath.join(tmp, "cache"),
      ffmpeg: tools.ffmpeg(),
      ffprobe: tools.ffprobe(),
      log: () => {},
    });

    const detections = [
      {
        kind: "subs" as const,
        id: "subs1",
        hash: "a1b2",
        text: "TEST",
        bbox: [60, 120, 260, 146] as [number, number, number, number],
        frame: [320, 180] as [number, number],
        pixels: [],
        spans: [
          { start: 0.5, end: 4.0, bbox: [60, 120, 260, 146] as [number, number, number, number] },
          { start: 6.0, end: 9.0, bbox: [60, 120, 260, 146] as [number, number, number, number] },
        ],
      },
    ];

    // Pass 1: method auto across both 5s chunks.
    const r1 = await cleanFile(
      input,
      out1,
      { method: "auto" },
      { detections, workDir, chunkSeconds: 5 },
    );
    expect(fs.existsSync(out1)).toBe(true);
    expect(r1.chunks_total).toBe(2);
    expect(r1.chunks_cleaned).toBe(2);
    expect(r1.chunks_reused).toBe(0);

    // Pass 2: tweak ONLY chunk 1 (6..9s) to smooth -> chunk 0 (0..5s) MUST be reused from cache!
    const r2 = await cleanFile(
      input,
      out2,
      {
        method: "auto",
        range_overrides: [{ start: 6, end: 9, selector: "subs1", method: "smooth" }],
      },
      { detections, workDir, chunkSeconds: 5 },
    );
    expect(fs.existsSync(out2)).toBe(true);
    expect(r2.chunks_total).toBe(2);
    expect(r2.chunks_reused).toBe(1);
    expect(r2.chunks_cleaned).toBe(1);
    expect(r2.stats.smooth).toBeGreaterThan(0);

    // Pass 3: explicit CPU opt-in (`device: "cpu"`) runs pure-Rust CPU + `sw-x264` chunks cleanly.
    const out3 = nodePath.join(tmp, "clean3.mp4");
    const r3 = await cleanFile(
      input,
      out3,
      { method: "inpaint", device: "cpu" },
      { detections, workDir, chunkSeconds: 5 },
    );
    expect(fs.existsSync(out3)).toBe(true);
    expect(r3.backend).toBe("cpu");
    expect(r3.encoder).toBe("sw-x264");
    expect(r3.stats.inpaint).toBeGreaterThan(0);

    // Pass 4: explicit subs_expand invalidates cached chunks and re-cleans cleanly (#56).
    const out4 = nodePath.join(tmp, "clean4.mp4");
    const r4 = await cleanFile(
      input,
      out4,
      { method: "smooth", subs_expand: 8, device: "cpu" },
      { detections, workDir, chunkSeconds: 5 },
    );
    expect(fs.existsSync(out4)).toBe(true);
    expect(r4.chunks_cleaned).toBe(2);
    expect(r4.stats.smooth).toBeGreaterThan(0);
  } finally {
    useNative(prevNative);
    fs.rmSync(tmp, { recursive: true, force: true });
  }
}, 30_000);

// Dec 2, the M1: with no AV1 decoder on the chip, `-hwaccel videotoolbox` gave no frame, so detect
// failed outright and removal hung on the decoder's unread stderr.
test("an AV1 file is detected and cleaned where the hardware can't decode it", async () => {
  const prevNative = useNative(null);
  const tmp = fs.mkdtempSync(nodePath.join(os.tmpdir(), "edit-clean-av1-"));
  try {
    native();
    if (!isReal()) return;
    const input = nodePath.join(tmp, "av1.mp4");
    const encoders = await tools.run([tools.ffmpeg(), "-hide_banner", "-encoders"]);
    if (!new TextDecoder().decode(encoders).includes("libsvtav1")) return;
    await tools.run([
      tools.ffmpeg(),
      "-y",
      "-hide_banner",
      "-loglevel",
      "error",
      "-f",
      "lavfi",
      "-i",
      "color=c=#384050:s=320x180:r=30:d=20",
      "-vf",
      "drawbox=x=60:y=120:w=200:h=26:color=white@1.0:t=fill",
      "-c:v",
      "libsvtav1",
      "-preset",
      "12",
      "-pix_fmt",
      "yuv420p",
      input,
    ]);

    native().init({
      home: tmp,
      cacheDir: nodePath.join(tmp, "cache"),
      ffmpeg: tools.ffmpeg(),
      ffprobe: tools.ffprobe(),
      log: () => {},
    });

    // Detection reads text with Apple Vision on a Mac; Linux's text model isn't in every test run.
    if (process.platform === "darwin") {
      const found = await native().cleanDetect(input, null, null);
      expect(found.width).toBe(320);
    }

    const box: [number, number, number, number] = [60, 120, 260, 146];
    const out = await cleanFile(
      input,
      nodePath.join(tmp, "clean.mp4"),
      { method: "smooth" },
      {
        workDir: nodePath.join(tmp, "work"),
        chunkSeconds: 10,
        detections: [
          {
            kind: "subs",
            id: "subs1",
            hash: "a1b2",
            text: "TEST",
            bbox: box,
            frame: [320, 180],
            pixels: [],
            spans: [{ start: 0.5, end: 8, bbox: box }],
          },
        ],
      },
    );
    expect(out.chunks_cleaned).toBe(1);
    expect(out.chunks_copied).toBe(1);
  } finally {
    useNative(prevNative);
    fs.rmSync(tmp, { recursive: true, force: true });
  }
}, 60_000);

// #61: nightly-110, a 90 min source of which the timeline played 1965 s was cleaned whole (~6 h on an M1 Air).
test("the source seconds a project plays are merged and ordered by where they first play, a cleaned copy's with them", () => {
  const video = (id: string, media: string, start: number, duration: number, source_in: number, speed = 1) => ({ id, type: "video", media, start, duration, source_in, speed });
  const project = {
    settings: { fps: 30 },
    media: [{ id: "m6" }, { id: "m6c", cleaned_from: "m6" }, { id: "other" }],
    clips: [
      video("a", "m6", 900, 300, 2000), // plays 2000–2010 s at 30 s on the timeline
      video("b", "m6c", 0, 300, 40), // 40–50 s, first
      video("c", "m6", 300, 300, 45), // 45–55 s, overlapping b's: one stretch
      video("d", "other", 600, 300, 0),
      video("e", "m6", 1200, 300, 3000, 2), // 20 s of source at twice the speed
      { id: "s", type: "audio", media: "m6", start: 0, duration: 300, source_in: 500, speed: 1 },
    ],
  } as unknown as Project;
  expect(usedRanges(project, "m6")).toEqual([[40, 55], [2000, 2010], [3000, 3020]]);
  expect(usedRanges(project, "nothing")).toEqual([]);
  // At 29.97 the same 300 frames are a little longer in the source.
  const ntsc = { ...project, settings: { fps: 30, ntsc: true } } as unknown as Project;
  expect(usedRanges(ntsc, "other")).toEqual([[0, 10.01]]);
});

test("only the chunks a project plays are cleaned, and a cleaned chunk no longer played is kept", async () => {
  const prevNative = useNative(null);
  const tmp = fs.mkdtempSync(nodePath.join(os.tmpdir(), "edit-clean-used-"));
  try {
    native();
    if (!isReal()) return;
    const input = nodePath.join(tmp, "sample.mp4");
    await tools.run([
      tools.ffmpeg(), "-y", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "color=c=#384050:s=320x180:r=15:d=20",
      "-vf", "drawbox=x=60:y=120:w=200:h=26:color=white@1.0:t=fill", "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", input,
    ]);
    native().init({ home: tmp, cacheDir: nodePath.join(tmp, "cache"), ffmpeg: tools.ffmpeg(), ffprobe: tools.ffprobe(), log: () => {} });
    const box: [number, number, number, number] = [60, 120, 260, 146];
    const detections = [{ kind: "subs" as const, id: "subs1", hash: "a1b2", text: "TEST", bbox: box, frame: [320, 180] as [number, number], pixels: [], spans: [{ start: 0, end: 20, bbox: box }] }];
    const workDir = nodePath.join(tmp, "work");
    const seen: ({ done: number; total: number } | null)[] = [];

    // Four 5 s chunks; only 12.5–13 s plays (with its margin, 10.5–15 s): the third chunk alone is cleaned.
    const first = await cleanFile(input, nodePath.join(tmp, "one.mp4"), { method: "smooth", device: "cpu" }, {
      detections, workDir, chunkSeconds: 5, used: [[12.5, 13]], onProgress: (_, chunks) => seen.push(chunks),
    });
    expect([first.chunks_total, first.chunks_cleaned, first.chunks_copied, first.chunks_unused]).toEqual([4, 1, 3, 3]);
    expect(seen.at(-1)).toEqual({ done: 1, total: 1 });
    const probe = new TextDecoder().decode(await tools.run([tools.ffprobe(), "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", first.output]));
    expect(Math.abs(Number(probe.trim()) - 20)).toBeLessThan(0.2);

    // Trimmed to the start: the first chunk is cleaned, the third's clean copy kept, the other two reused as copied.
    const second = await cleanFile(input, nodePath.join(tmp, "two.mp4"), { method: "smooth", device: "cpu" }, {
      detections, workDir, chunkSeconds: 5, used: [[0.5, 1]],
    });
    expect([second.chunks_cleaned, second.chunks_reused, second.chunks_unused]).toEqual([1, 3, 2]);
  } finally {
    useNative(prevNative);
    fs.rmSync(tmp, { recursive: true, force: true });
  }
}, 60_000);
