// Masters: the footage Edit stores (Sphe, Dec 6). Each import's original, in R2 and in each Mac's cache, is a standard
// master: at most 1080p, at most 30 fps, H.265 8-bit 4:2:0 in an MP4 (`hvc1`, faststart), for smaller downloads and
// less laptop disk. What Edit plays (proxies, pieces, scrub copies, the timeline's pictures) and exports (review
// links, YouTube) stay H.264 as before: H.265 seeks slower and many browsers can't play it.
//
// The rules (`plan`):
// - Size: fit inside 1920x1080 (1080x1920 for portrait footage: 1080p either way up), keeping the aspect, even sides,
//   never larger than the source.
// - Rate: a source at 30 fps or below keeps its exact rate (29.97 stays 30000/1001). Above 30 it comes down by
//   halving: 59.94 → 29.97, 60 → 30, 50 → 25, 48 → 24, 120 → 30; a rate whose halving lands on none of those → 30.
//   A variable-rate source (a phone's) becomes constant at its nominal rate. Sound is never retimed: copied when it's
//   AAC, else AAC 192k.
// - Encoder (`encoders`): the same choice as everything else Edit encodes (tools.ts `videoHardware`): VideoToolbox on a
//   Mac (`-q:v`), NVENC where an NVIDIA card answers (constant quality, `-cq`), and libx265 at CRF 20 `veryfast`
//   wherever the hardware fails or there's none, the way review copies fall back (reviews.ts `encodeReview`).
//   A quality target, set high, with one ceiling: never more than 3/4 of the source's own video bitrate. Measured on
//   mandalorian (Dec 6, a 60 s stretch of a typical YouTube 1080p60 download at 4.5 Mbit/s, VMAF against the source at
//   30 fps): NVENC CQ 20 uncapped came out at 190% of the source's size (VMAF 99.5), CQ 26 at 95% (98.8); CQ 21
//   under the ceiling at 79% (98.3). The ceiling only binds on footage already squeezed thin; a camera's or a phone's
//   original (tens of Mbit/s) is held by the quality alone. VideoToolbox takes `-maxrate` as a hard limit on every
//   second (its `-bufsize` is ignored) and averages about 2/3 of it, so it's given the ceiling times `VT_LIMIT` to
//   average at the ceiling as the others do. Measured on the M1 Air (Dec 6, a 60 s excerpt of a 1080p60 YouTube
//   download at 5.6 Mbit/s): given the ceiling itself, 51% of the source's size at VMAF 95.9 whatever its `-q:v`;
//   given 1.5x, 73% at 98.7, where libx265 made 73% at 98.6; uncapped, 82% at 99.2.
// - A keyframe at least every 5 s (`KEYFRAME_SECONDS`), closed GOPs: excerpts are copied from the keyframe before.
// - Skipped (`plan` says why) when the source is already H.265, within 1080p, at 30 fps or below and constant. A
//   master that came out bigger than a source it didn't need to shrink or slow down is dropped too (`worthIt`).
//
// A master is checked before anything takes it (`verify`): its length within one frame of the source's, its sound as
// long as the source's (to an AAC frame), its first sound and picture as far apart as the source's, and its frame
// count what its rate and length make. Only then is the source let go here (cache_cleanup.ts, through
// `isSourceCopy`: once R2 holds it at its size), and kept in R2 under its own key beside the master (`sourceKeyOf`).
// One that no encoder makes to pass leaves the source stored as it came (`madeOrAsItCame`): the import never fails
// for its master.
//
// Where masters are made: a file imported from this Mac (import.ts `masterOf`, cloud or local-first), a YouTube
// download whole (cloud_media `youtubeOriginal`, script.ts `originalHere`) or a range of one (`youtubeExcerpts`), and
// an excerpt cut from an original stored as it came (`excerptMedia`, Drive's included). The relay copies a Drive file
// to R2 untouched: that copy is its kept source, and the excerpts the first Mac cuts from it are masters. Not made: a
// cleaned copy, a render, a voice-over (Edit's own, `fromOutside`), and footage stored before Dec 6, used as it is.
// The farm reads whatever original is stored, so it reads masters with no change of its own.
//
// The import shows the conversion while it runs (`edit jobs`: "making its master, 42%", with the time left), and it
// never holds the server's thread: FFmpeg runs as a child process and its report is read as it comes.

import * as fs from "node:fs";

import * as cloudMedia from "./cloud_media.ts";
import * as diag from "./diag.ts";
import * as gpuCard from "./gpu.ts";
import * as encoder from "./encoder.ts";
import * as jobs from "./jobs.ts";
import * as localFirst from "./local_first.ts";
import type { Probe } from "./model.ts";
import { isFile, join, parent } from "./paths.ts";
import * as storage from "./storage.ts";
import * as tools from "./tools.ts";

/** The box a master fits in (landscape; portrait footage fits it turned). */
export const BOX = { long: 1920, short: 1080 };
/** The most frames a second a master keeps. */
export const MOST_FPS = 30;
/** The quality each encoder aims for (see the top), and libx265's speed (NVENC p3 matches export.rs: 2.2x faster than p5 at identical quality). */
export const QUALITY = { nvencCq: 21, videotoolboxQ: 65, x265Crf: 20, x265Preset: "veryfast", nvencPreset: "p3" };
/**
 * The most seconds between a master's keyframes: an excerpt is copied from the keyframe before its range (script.ts
 * `cut`), so a longer gap is more downloaded and more heard by Scribe for each (the encoders' own 250 frames, 50 s at
 * 5 fps, sent a compilation's three cases 200 s where 120 s had gone). YouTube's own are about this far apart.
 */
export const KEYFRAME_SECONDS = 5;
/** The ceiling, as a share of the source's own video bitrate. */
export const CEILING = 0.75;
/** VideoToolbox's `-maxrate`, as a multiple of the ceiling: it holds every second to it and averages 2/3 of it (see the top). */
export const VT_LIMIT = 1.5;
/** Sound that isn't AAC becomes AAC at this rate. */
export const AUDIO_RATE = "192k";
/** A master's file name ends so: what tells a master's key from an original stored as it came (`isMasterKey`). */
export const MASTER_SUFFIX = ".master.mp4";

/** A frame rate, as a fraction. */
export interface Rate {
  num: number;
  den: number;
}

const rateValue = (rate: Rate): number => rate.num / rate.den;
const sameRate = (a: Rate, b: Rate): boolean => a.num * b.den === b.num * a.den;
const rateText = (rate: Rate): string => (rate.den === 1 ? String(rate.num) : `${rate.num}/${rate.den}`);

/** The rates a source above 30 may come down to, and the standard rates a variable one is taken to be nominally. */
const TARGETS: Rate[] = [
  { num: 24000, den: 1001 },
  { num: 24, den: 1 },
  { num: 25, den: 1 },
  { num: 30000, den: 1001 },
  { num: 30, den: 1 },
];
const NOMINAL: Rate[] = [
  ...TARGETS,
  { num: 48000, den: 1001 },
  { num: 48, den: 1 },
  { num: 50, den: 1 },
  { num: 60000, den: 1001 },
  { num: 60, den: 1 },
  { num: 100, den: 1 },
  { num: 120000, den: 1001 },
  { num: 120, den: 1 },
];

/** What FFmpeg says of a file that a master's plan and check need. */
export interface Info {
  codec: string;
  /** As stored. */
  width: number;
  height: number;
  /** As shown: turned for a rotated phone video, stretched by a non-square pixel. */
  shownWidth: number;
  shownHeight: number;
  /** The stream's own rate (`r_frame_rate`) and its average (`avg_frame_rate`). */
  rate: Rate;
  average: Rate;
  /** Its frames come at a varying pace (a phone's). */
  variable: boolean;
  pixFmt: string;
  /** The picture's length (s), and where it starts. */
  duration: number;
  videoStart: number;
  /** Frames counted (packets), when asked for. */
  frames: number | null;
  /** The video's bits a second, when known. */
  videoBitrate: number | null;
  audio: { codec: string; duration: number; start: number; sampleRate: number } | null;
  /** Non-square pixel aspect ratio (requires scaling to square pixels even when not shrunk). */
  anamorphic?: boolean;
  bytes: number;
}

const fraction = (text: unknown): Rate | null => {
  if (typeof text !== "string") return null;
  const [num, den = "1"] = text.split("/");
  const n = Number(num);
  const d = Number(den);
  return Number.isFinite(n) && Number.isFinite(d) && n > 0 && d > 0 ? { num: n, den: d } : null;
};

const textOf = (value: unknown): string => (typeof value === "string" ? value : "");
const numberOf = (value: unknown): number | null => {
  const n = typeof value === "string" ? Number(value) : typeof value === "number" ? value : NaN;
  return Number.isFinite(n) ? n : null;
};

/** Reads `path` for a master's plan or check (`count`: its frames counted too, using container `nb_frames` when present). */
export async function inspect(path: string, count = false, signal?: AbortSignal): Promise<Info> {
  const probeArgs = [tools.ffprobe(), "-v", "error", "-print_format", "json", "-show_format", "-show_streams", path];
  const parsed = JSON.parse(new TextDecoder().decode(await tools.run(probeArgs, signal === undefined ? {} : { signal }))) as { streams?: Record<string, unknown>[]; format?: Record<string, unknown> };
  const streams = parsed.streams ?? [];
  const video = streams.find((one) => one.codec_type === "video" && (one.disposition as { attached_pic?: number } | undefined)?.attached_pic !== 1);
  if (video === undefined) throw new Error(`${path} has no picture`);
  let frames: number | null = null;
  if (count) {
    // MP4 stores exact sample count in `moov/stsz` (`nb_frames`), avoiding a full-file packet scan.
    frames = numberOf(video.nb_frames);
    if (frames === null) {
      const counted = JSON.parse(
        new TextDecoder().decode(
          await tools.run([tools.ffprobe(), "-v", "error", "-print_format", "json", "-show_streams", "-count_packets", "-select_streams", "v:0", path], signal === undefined ? {} : { signal }),
        ),
      ) as { streams?: Record<string, unknown>[] };
      const v0 = counted.streams?.find((one) => one.codec_type === "video");
      frames = v0 === undefined ? null : numberOf(v0.nb_read_packets);
    }
  }
  const sound = streams.find((one) => one.codec_type === "audio");
  const width = numberOf(video.width) ?? 0;
  const height = numberOf(video.height) ?? 0;
  const rate = fraction(video.r_frame_rate) ?? { num: 30, den: 1 };
  const average = fraction(video.avg_frame_rate) ?? rate;
  const sar = fraction(video.sample_aspect_ratio) ?? { num: 1, den: 1 };
  const rotation = (video.side_data_list as { rotation?: number }[] | undefined)?.find((one) => typeof one.rotation === "number")?.rotation ?? numberOf((video.tags as Record<string, unknown> | undefined)?.rotate) ?? 0;
  const turned = Math.abs(Math.round(rotation / 90)) % 2 === 1;
  const stretched = sar.num > 0 && sar.den > 0 ? Math.round((width * sar.num) / sar.den) : width;
  const format = parsed.format ?? {};
  const duration = numberOf(video.duration) ?? numberOf(format.duration) ?? 0;
  const total = numberOf(format.bit_rate);
  const audioRate = sound === undefined ? 0 : (numberOf(sound.bit_rate) ?? 0);
  const videoBitrate = numberOf(video.bit_rate) ?? (total !== null ? Math.max(total - audioRate, 0) : null);
  const tagged = numberOf((video.tags as Record<string, unknown> | undefined)?.NUMBER_OF_FRAMES);
  // MPEG-TS stores no lengths: FFprobe's sound length there falls short of its last packets (Dec 10: 206.498 s for
  // sound its master, the same packets copied into an MP4, said was 206.583). Read from where its last packet ends
  // instead. Not its frames counted: a recorder's sound has gaps, which an MP4 keeps as time (205.845 s counted).
  const transport = textOf(format.format_name).split(",").includes("mpegts");
  const soundStart = sound === undefined ? 0 : (numberOf(sound.start_time) ?? 0);
  const soundEnd = transport && sound !== undefined ? await soundEndOf(path, numberOf(format.duration) ?? duration, numberOf(format.start_time) ?? 0, signal) : null;
  const sampleRate = sound === undefined ? 48000 : (numberOf(sound.sample_rate) ?? 48000);
  return {
    codec: textOf(video.codec_name),
    width,
    height,
    shownWidth: turned ? height : stretched,
    shownHeight: turned ? stretched : height,
    rate,
    average,
    variable: variableRate(rate, average, tagged, duration),
    pixFmt: textOf(video.pix_fmt),
    duration,
    videoStart: numberOf(video.start_time) ?? 0,
    frames,
    videoBitrate: videoBitrate !== null && videoBitrate > 0 ? videoBitrate : null,
    audio: sound === undefined ? null : { codec: textOf(sound.codec_name), duration: soundEnd !== null && soundEnd > soundStart ? soundEnd - soundStart : (numberOf(sound.duration) ?? duration), start: soundStart, sampleRate },
    anamorphic: sar.num !== sar.den,
    bytes: numberOf(format.size) ?? 0,
  };
}

/** Where `path`'s first sound's last packet ends (s, its own clock), from its last half minute's packets; null when FFprobe can't say. */
async function soundEndOf(path: string, length: number, start: number, signal?: AbortSignal): Promise<number | null> {
  const from = Math.max(0, start + length - 30);
  const args = [tools.ffprobe(), "-v", "error", "-select_streams", "a:0", "-read_intervals", `${from.toFixed(3)}%`, "-show_entries", "packet=pts_time,duration_time", "-of", "csv=p=0", path];
  const read = new TextDecoder().decode(await tools.run(args, signal === undefined ? {} : { signal }));
  let end: number | null = null;
  for (const line of read.split("\n")) {
    const [at, lasts] = line.split(",").map(Number);
    if (at !== undefined && lasts !== undefined && Number.isFinite(at) && Number.isFinite(lasts)) end = Math.max(end ?? 0, at + lasts);
  }
  return end;
}

/**
 * Whether frames come at a varying pace: the stream's rate and its average apart by more than half a percent (a
 * phone's: r 30, average 29.87; or r 90000 for a timebase), or a rate no camera shoots at.
 */
function variableRate(rate: Rate, average: Rate, _frames: number | null, _duration: number): boolean {
  const r = rateValue(rate);
  const a = rateValue(average);
  if (r > 240) return true;
  return Math.abs(r - a) / Math.max(r, 1e-9) > 0.005;
}

/** The nearest standard rate within 1.5%, else null. */
function standardNear(value: number): Rate | null {
  let best: Rate | null = null;
  for (const one of NOMINAL) {
    const off = Math.abs(rateValue(one) - value) / value;
    if (off <= 0.015 && (best === null || off < Math.abs(rateValue(best) - value) / value)) best = one;
  }
  return best;
}

/**
 * The rate a source plays at nominally: its own when constant; a variable one's stream rate when that's a standard rate
 * its frames average within 1.5% of, else the standard rate nearest its average, else its average rounded.
 */
export function nominalRate(info: Pick<Info, "rate" | "average" | "variable">): Rate {
  if (!info.variable) return info.rate;
  const standard = NOMINAL.some((one) => sameRate(one, info.rate));
  const average = rateValue(info.average);
  // A phone that says 30 and averages 29.87 shot at 30, not 29.97.
  if (standard && Math.abs(average - rateValue(info.rate)) / rateValue(info.rate) <= 0.015) return info.rate;
  return standardNear(average) ?? (standard ? info.rate : { num: Math.max(1, Math.round(average)), den: 1 });
}

/** The master's rate (see the top): its own at 30 or below, else halved to a standard rate, else 30. */
export function masterRate(info: Pick<Info, "rate" | "average" | "variable">): Rate {
  const nominal = nominalRate(info);
  if (rateValue(nominal) <= MOST_FPS + 0.001) return nominal;
  let halved = nominal;
  while (rateValue(halved) > MOST_FPS + 0.001) halved = halved.num % 2 === 0 ? { num: halved.num / 2, den: halved.den } : { num: halved.num, den: halved.den * 2 };
  return TARGETS.find((one) => sameRate(one, halved)) ?? { num: 30, den: 1 };
}

/** The master's size: within the box (turned for portrait), the aspect kept, even sides, never larger. */
export function masterSize(width: number, height: number): { width: number; height: number } {
  const portrait = height > width;
  const boxW = portrait ? BOX.short : BOX.long;
  const boxH = portrait ? BOX.long : BOX.short;
  const scale = Math.min(1, boxW / width, boxH / height);
  const even = (value: number) => Math.max(2, Math.floor(value / 2) * 2);
  return { width: even(width * scale), height: even(height * scale) };
}

/** How a master is made from a source, or why none is. */
export type Plan =
  | { skip: string }
  | {
      width: number;
      height: number;
      rate: Rate;
      /** Frames dropped or made constant (anything but one frame in, one frame out). */
      retimed: boolean;
      /** Its picture made smaller. */
      shrunk: boolean;
      /** Needs explicit scale filter (shrunk or non-square pixels). */
      rescale?: boolean;
      audio: "copy" | "aac" | "none";
      /** The most bits a second its picture may take (the ceiling), or null with no ceiling. */
      maxrate: number | null;
    };

/** The master `info`'s source makes (see the top). */
export function plan(info: Info): Plan {
  const rate = masterRate(info);
  const size = masterSize(info.shownWidth, info.shownHeight);
  const shrunk = size.width !== info.shownWidth || size.height !== info.shownHeight;
  const rescale = shrunk || info.anamorphic === true;
  const retimed = info.variable || !sameRate(rate, info.rate);
  const hevc = info.codec === "hevc";
  if (hevc && !shrunk && !retimed) return { skip: `already H.265 at ${info.shownWidth}x${info.shownHeight}, ${rateText(info.rate)} fps` };
  const audio = info.audio === null ? "none" : info.audio.codec === "aac" ? "copy" : "aac";
  const maxrate = info.videoBitrate === null ? null : Math.max(Math.round(info.videoBitrate * CEILING), 64_000);
  return { width: size.width, height: size.height, rate, retimed, shrunk, rescale, audio, maxrate };
}

/** A master's probe as the media record keeps it, from its source's: the master's size and rate, the same length. */
export function plannedProbe(probe: Probe, made: Exclude<Plan, { skip: string }>): Probe {
  return { ...probe, width: made.width, height: made.height, fps: rateValue(made.rate) };
}

// ---------------------------------------------------------------------------
// Keys.

/** Whether R2 key `key` is a master's (`MASTER_SUFFIX`). */
export const isMasterKey = (key: string): boolean => key.endsWith(MASTER_SUFFIX);

/** The master's key beside where the source would have been stored (`<folder>/<stem>.master.mp4`). */
export function masterKeyOf(originalKey: string): string {
  if (isMasterKey(originalKey)) return originalKey;
  const slash = originalKey.lastIndexOf("/");
  const name = originalKey.slice(slash + 1);
  const dot = name.lastIndexOf(".");
  const stem = dot > 0 ? name.slice(0, dot) : name;
  return `${originalKey.slice(0, slash + 1)}${stem}${MASTER_SUFFIX}`;
}

/**
 * The untouched source's key, beside its master: `<folder>/source/<name>`. Under `edit/originals/`, so this Mac's copy
 * of it is an original to the cache (ledger.ts: let go only once R2 holds it at its size). R2 keeps it until its
 * project is done and the footage sweep clears its source's footage (relay db/ports/footage-plan.ts `targetsOf`).
 */
export function sourceKeyOf(originalKey: string): string {
  const slash = originalKey.lastIndexOf("/");
  return `${originalKey.slice(0, slash + 1)}source/${originalKey.slice(slash + 1)}`;
}

/** The registry's record of an untouched source: its footage's own, marked so (`sha256:<hex>#source`). */
export const sourceRecordOf = (source: string): string => `${source}#source`;

/** Whether `path` (in `<cache>/cloud/`) is a copy here of a source its verified master replaced: the cache lets it go once R2 holds it (cache_cleanup.ts). */
export function isSourceCopy(cache: string, path: string): boolean {
  const originals = `${join(cache, "cloud", "originals")}/`;
  return path.startsWith(originals) && /\/source\/[^/]+$/u.test(path.slice(originals.length - 1));
}

// ---------------------------------------------------------------------------
// Making one.

/** One encoder's way of making a master's picture: its name and its `-c:v …` with quality and ceiling. */
export interface Encoder {
  name: string;
  args: (made: Exclude<Plan, { skip: string }>) => string[];
  /** FFmpeg's input options for decoding on the same hardware. */
  decode: string[];
}

const ceiling = (made: Exclude<Plan, { skip: string }>): string[] => (made.maxrate === null ? [] : ["-maxrate", String(made.maxrate), "-bufsize", String(made.maxrate * 2)]);

const X265: Encoder = {
  name: "libx265",
  decode: [],
  args: (made) => [
    "-c:v",
    "libx265",
    "-preset",
    QUALITY.x265Preset,
    "-crf",
    String(QUALITY.x265Crf),
    "-x265-params",
    ["log-level=error", "open-gop=0", ...(made.maxrate === null ? [] : [`vbv-maxrate=${Math.round(made.maxrate / 1000)}`, `vbv-bufsize=${Math.round((made.maxrate * 2) / 1000)}`])].join(":"),
  ],
};

/** Tests swap these (a hardware encoder that fails, to see the fallback). */
export const hooks = {
  hardware: (card: gpuCard.Slot | null): tools.VideoHardware | null => tools.videoHardware(card),
};

/** The encoders to try, first to last: this machine's hardware (NVIDIA's with `card`, a slot of the machine's: gpu.ts), then libx265. */
export function encoders(card: gpuCard.Slot | null = null): Encoder[] {
  const hardware = hooks.hardware(card);
  const out: Encoder[] = [];
  if (hardware === "nvenc") {
    out.push({
      name: "hevc_nvenc",
      decode: ["-hwaccel", "cuda"],
      args: (made) => ["-c:v", "hevc_nvenc", "-preset", QUALITY.nvencPreset, "-tune", "hq", "-rc", "vbr", "-cq", String(QUALITY.nvencCq), "-b:v", "0", ...ceiling(made)],
    });
  } else if (hardware === "videotoolbox") {
    out.push({
      name: "hevc_videotoolbox",
      decode: ["-hwaccel", "videotoolbox"],
      args: (made) => ["-c:v", "hevc_videotoolbox", "-q:v", String(QUALITY.videotoolboxQ), "-allow_sw", "0", ...(made.maxrate === null ? [] : ["-maxrate", String(Math.round(made.maxrate * VT_LIMIT))])],
    });
  }
  out.push(X265);
  return out;
}

/** Optional second output in the same FFmpeg decode pass: the 720p short-GOP H.264 working copy (`local_first.ts`). */
export interface WorkingOutput {
  out: string;
  width: number;
  height: number;
  fps: number;
  bitrate: number;
  audio: string;
  keyframe_s: number;
  hasAudio: boolean;
}

function workingCodec(encoder: Encoder, bitrate: number, card: gpuCard.Slot | null): string[] {
  const kbps = Math.round(bitrate / 1000);
  if (encoder.name === "hevc_videotoolbox") {
    return ["-c:v", "h264_videotoolbox", "-prio_speed", "1", "-b:v", `${kbps}k`, "-maxrate", `${Math.round(kbps * 1.25)}k`, "-bufsize", `${kbps * 2}k`];
  }
  if (encoder.name === "hevc_nvenc") {
    return ["-c:v", "h264_nvenc", "-preset", "p4", "-rc", "vbr", "-cq", "28", "-b:v", "0", "-maxrate", `${kbps}k`, "-bufsize", `${kbps * 2}k`];
  }
  return [...tools.h264(card), "-b:v", `${kbps}k`, "-maxrate", `${Math.round(kbps * 1.25)}k`, "-bufsize", `${kbps * 2}k`];
}

/** FFmpeg's whole command for a master of `input` into `out` with `encoder` (optionally emitting `working` in the same decode pass). */
export function command(
  input: string,
  out: string,
  made: Exclude<Plan, { skip: string }>,
  encoder: Encoder,
  seconds = 0,
  working?: WorkingOutput,
  card: gpuCard.Slot | null = null,
): string[] {
  // The picture never past the source's (its sound is never cut): at a lower rate the last frames' rounding ran a
  // 60 fps file's master 50 ms long. The `fps` filter alone sets the rate: `-r` (or `-fps_mode cfr`) also filled a
  // picture that starts after its sound with copies of its first frame from 0 (Dec 10, JJ's WatchGuard `.ts` excerpts:
  // every master 0.1–0.3 s long, refused by its check on both encoders, on every retry); it keeps its own start instead.
  const baseFilters = [
    ...(made.rescale !== false && (made.shrunk || made.rescale === true) ? [`scale=${made.width}:${made.height}:flags=lanczos`] : []),
    "setsar=1",
    `fps=${rateText(made.rate)}`,
    ...(seconds > 0 ? [`trim=duration=${seconds.toFixed(6)}`] : []),
    "format=yuv420p",
  ];
  const sound = made.audio === "copy" ? ["-c:a", "copy"] : made.audio === "aac" ? ["-c:a", "aac", "-b:a", AUDIO_RATE] : [];
  const masterVideo = [
    ...encoder.args(made),
    "-g",
    String(Math.max(1, Math.round((made.rate.num / made.rate.den) * KEYFRAME_SECONDS))),
    "-profile:v",
    "main",
    "-tag:v",
    "hvc1",
  ];
  const head = [
    tools.ffmpeg(),
    "-hide_banner",
    "-nostdin",
    "-y",
    "-v",
    "error",
    "-progress",
    "pipe:1",
    "-nostats",
    ...encoder.decode,
    ...tools.urlArgs(input),
    "-protocol_whitelist",
    tools.protocols(input),
    "-i",
    input,
  ];
  if (working === undefined) {
    return [
      ...head,
      "-map",
      "0:v:0",
      ...(made.audio === "none" ? [] : ["-map", "0:a:0"]),
      "-map_chapters",
      "-1",
      "-vf",
      baseFilters.join(","),
      ...masterVideo,
      ...sound,
      "-movflags",
      "+faststart",
      "-f",
      "mp4",
      out,
    ];
  }
  const wGop = String(Math.max(1, Math.round(working.fps * working.keyframe_s)));
  const wScale = `scale=w=${working.width}:h=${working.height}:out_color_matrix=bt709:out_range=tv,format=yuv420p`;
  const graph = `[0:v:0]${baseFilters.join(",")},split=2[mv][wv];[wv]${wScale}[wout]`;
  return [
    ...head,
    "-filter_complex",
    graph,
    "-map",
    "[mv]",
    ...(made.audio === "none" ? [] : ["-map", "0:a:0"]),
    "-map_chapters",
    "-1",
    ...masterVideo,
    ...sound,
    "-movflags",
    "+faststart",
    "-f",
    "mp4",
    out,
    "-map",
    "[wout]",
    ...(working.hasAudio ? ["-map", "0:a:0?", "-c:a", "aac", "-b:a", working.audio, "-ac", "2"] : ["-an"]),
    "-sn",
    "-dn",
    "-map_chapters",
    "-1",
    "-colorspace",
    "bt709",
    "-color_primaries",
    "bt709",
    "-color_trc",
    "bt709",
    "-color_range",
    "tv",
    ...workingCodec(encoder, working.bitrate, card),
    "-g",
    wGop,
    "-bf",
    "0",
    "-force_key_frames",
    `expr:gte(t,n_forced*${working.keyframe_s})`,
    "-movflags",
    "+faststart",
    "-f",
    "mp4",
    working.out,
  ];
}

/** Masters being made now, for `edit jobs`: what, its share made, the time left, and how to stop it. */
const making = new Map<string, { what: string; project: string; share: number; started: number; etaS: number | null; stop: AbortController }>();
let nextMaking = 1;

/** Listed in `edit jobs` from the first master made (not as this module loads: jobs.ts may still be loading then). */
let shown = false;
function showMaking(): void {
  if (shown) return;
  shown = true;
  jobs.show(
    () =>
      [...making.entries()].map(([id, one]) => ({
        key: `master:${one.project}:${id}`,
        kind: "import",
        project: one.project,
        state: "running" as const,
        step: `making the master of ${one.what}, ${Math.round(one.share * 100)}%`,
        ...(one.etaS === null ? {} : { eta_s: one.etaS }),
        updated_ms: Date.now(),
      })),
    (key) => {
      const found = /^master:[^:]*:(\d+)$/u.exec(key);
      const one = found === null ? undefined : making.get(found[1]!);
      if (one === undefined) return null;
      one.stop.abort(new Error("its master was cancelled"));
      return { dropped: `the master of ${one.what} (its import fails; import it again to make it)` };
    },
  );
}

/** How a master's progress is told: the share of the source made, and the seconds left when known. */
export type Tell = (share: number, etaS: number | null) => void;

/**
 * How long an encode may go without making a frame before it's taken for stalled: killed, said, and the next encoder
 * tried (Dec 6: a hardware encoder that hung instead of refusing held its import until someone cancelled it; none was
 * seen on the M1 Air, but nothing else would end that wait). FFmpeg reports its progress twice a second, and a 4K60
 * source decodes at ~1.4x realtime there, so two minutes without a frame is never a slow encode. Tests change `ms`.
 */
export const STALL = { ms: 120_000 };

/** Runs one encode, telling its progress from FFmpeg's report as it comes; its stderr's words when it fails. */
async function encode(argv: string[], duration: number, tell: (share: number) => void, signal: AbortSignal): Promise<void> {
  const child = Bun.spawn(argv, { stdin: "ignore", stdout: "pipe", stderr: "pipe" });
  const kill = () => child.kill();
  signal.addEventListener("abort", kill, { once: true });
  // Ended by a frame made within `STALL.ms`, the encode's end, or its kill.
  let made = -1;
  // On the monotonic clock, which stands still while the Mac sleeps: on the wall clock a Mac that slept mid-encode
  // took it for stalled the moment it woke (Dec 10, JJ: "no frame for 120 s" 50 s into an encode).
  let moved = performance.now();
  let stalled = false;
  const watch = setInterval(() => {
    if (performance.now() - moved <= STALL.ms) return;
    stalled = true;
    child.kill();
  }, Math.min(5_000, Math.max(50, STALL.ms / 4)));
  let stderr = "";
  const errors = (async () => {
    const decoder = new TextDecoder();
    for await (const chunk of child.stderr) stderr = (stderr + decoder.decode(chunk)).slice(-16_000);
  })();
  const decoder = new TextDecoder();
  let pending = "";
  for await (const chunk of child.stdout) {
    pending += decoder.decode(chunk);
    let at = pending.indexOf("\n");
    while (at >= 0) {
      const line = pending.slice(0, at);
      pending = pending.slice(at + 1);
      const time = /^out_time_(?:us|ms)=(\d+)$/u.exec(line.trim());
      if (time !== null && Number(time[1]) > made) {
        made = Number(time[1]);
        moved = performance.now();
      }
      if (time !== null && duration > 0) tell(Math.min(1, Number(time[1]) / 1e6 / duration));
      at = pending.indexOf("\n");
    }
  }
  const code = await child.exited;
  clearInterval(watch);
  await errors;
  signal.removeEventListener("abort", kill);
  if (signal.aborted) throw signal.reason instanceof Error ? signal.reason : new Error("its master was cancelled");
  if (stalled) throw new Error(`it made no frame for ${Math.round(STALL.ms / 1000)} s, so it was stopped`);
  if (code !== 0) {
    const error = new Error(tools.ffmpegSaid(stderr) ?? `ffmpeg exited ${code}`) as Error & { stderr?: string };
    error.stderr = stderr;
    throw error;
  }
}

/** Why a master didn't pass its check. */
export class NotVerified extends Error {}

/**
 * Checks master `out` against its source (see the top): its length within a frame, its sound as long (to an AAC frame,
 * 1024 samples), the gap between its first sound and picture as the source's (within a frame), its frames as many as
 * its rate and length make. Its look, for the media record.
 */
export async function verify(source: Info, out: string, made: Exclude<Plan, { skip: string }>, signal?: AbortSignal): Promise<Info> {
  const master = await inspect(out, true, signal);
  const frame = 1 / rateValue(made.rate);
  const sourceFrame = 1 / rateValue(source.variable ? source.average : source.rate);
  const off = (what: string, a: number, b: number, most: number) => {
    if (Math.abs(a - b) > most + 1e-6) throw new NotVerified(`its ${what} is ${a.toFixed(3)} where the source's is ${b.toFixed(3)} (at most ${most.toFixed(3)} apart)`);
  };
  if (master.codec !== "hevc") throw new NotVerified(`it's ${master.codec}, not H.265`);
  if (master.width !== made.width || master.height !== made.height) throw new NotVerified(`it's ${master.width}x${master.height}, not ${made.width}x${made.height}`);
  if (!sameRate(master.rate, made.rate)) throw new NotVerified(`its rate is ${rateText(master.rate)}, not ${rateText(made.rate)}`);
  // A frame of either: the source's last frame lasts its own frame, the master's its own.
  off("length", master.duration, source.duration, Math.max(frame, sourceFrame));
  if (master.frames !== null) {
    const expected = Math.round(master.duration * rateValue(made.rate));
    if (Math.abs(master.frames - expected) > 1) throw new NotVerified(`it has ${master.frames} frames where ${expected} were expected`);
  }
  if ((source.audio === null) !== (master.audio === null)) throw new NotVerified(source.audio === null ? "it has sound the source hasn't" : "its sound is missing");
  if (source.audio !== null && master.audio !== null) {
    off("sound's length", master.audio.duration, source.audio.duration, 1024 / Math.max(source.audio.sampleRate, 8000) + 1e-3);
    off("sound's offset from the picture", master.audio.start - master.videoStart, source.audio.start - source.videoStart, Math.max(frame, sourceFrame));
  }
  return master;
}

/** What a master's making gave. */
export interface Made {
  info: Info;
  encoder: string;
  ms: number;
}

/**
 * Makes `input`'s master at `out` per `made` (`project`, `what`: for `edit jobs`), on the first encoder that makes one
 * that passes its check (`verify`): the hardware, then libx265 (a hardware encoder that failed or made one that didn't
 * pass is said, and the next tried). Written beside `out` and moved there only once checked, and once `before` (given
 * the checked master) says it's wanted: null when it isn't.
 */
export async function make(
  input: string,
  source: Info,
  out: string,
  made: Exclude<Plan, { skip: string }>,
  options: { what: string; project?: string; tell?: Tell; signal?: AbortSignal; before?: (info: Info, partial: string) => Promise<boolean>; workingOut?: string } = { what: "the footage" },
): Promise<Made | null> {
  showMaking();
  const id = String(nextMaking++);
  const stop = new AbortController();
  const onAbort = () => stop.abort(options.signal?.reason);
  options.signal?.addEventListener("abort", onAbort, { once: true });
  const one = { what: options.what, project: options.project ?? "-", share: 0, started: Date.now(), etaS: null as number | null, stop };
  making.set(id, one);
  const held = encoder.hold(`the master of ${options.what}`, "background");
  // The card with a slot of the machine's (gpu.ts), given back as the master's made; else libx265.
  const card = gpuCard.video(`the master of ${options.what}`);
  const partial = `${out}.partial.mp4`;
  const workingFinal = options.workingOut;
  const workingPartial = workingFinal !== undefined && !isFile(workingFinal) ? `${workingFinal}.partial.mp4` : null;
  if (parent(out) !== null) fs.mkdirSync(parent(out)!, { recursive: true });
  if (workingPartial !== null && parent(workingPartial) !== null) fs.mkdirSync(parent(workingPartial)!, { recursive: true });
  const makeWorkingSpec = (): WorkingOutput | undefined => {
    if (workingPartial === null) return undefined;
    const [w, h] = localFirst.workingSize(made.width, made.height);
    const fps = localFirst.workingFps(rateValue(made.rate));
    return {
      out: workingPartial,
      width: w,
      height: h,
      fps,
      bitrate: localFirst.workingRate(source.bytes, source.duration),
      audio: localFirst.WORKING.audio,
      keyframe_s: localFirst.WORKING.keyframe_s,
      hasAudio: source.audio !== null,
    };
  };
  try {
    let last: unknown = null;
    for (const way of encoders(card)) {
      // Try single-decode dual-output first when requested; if dual-output fails on a hardware encoder,
      // retry master-only on the same hardware encoder before falling back to libx265.
      const workingSpec = makeWorkingSpec();
      const tries: (WorkingOutput | undefined)[] = workingSpec !== undefined ? [workingSpec, undefined] : [undefined];
      for (const working of tries) {
        const began = Date.now();
        one.share = 0;
        try {
          await encode(command(input, partial, made, way, source.duration, working, card), source.duration, (share) => {
            one.share = share;
            const spent = (Date.now() - began) / 1000;
            one.etaS = share > 0.02 ? Math.max(0, Math.round((spent / share) * (1 - share))) : null;
            options.tell?.(share, one.etaS);
          }, stop.signal);
          const info = await verify(source, partial, made, stop.signal);
          // What has to happen before a master is taken (its source kept), or it isn't wanted after all.
          if (options.before !== undefined && !(await options.before(info, partial))) {
            fs.rmSync(partial, { force: true });
            if (workingPartial !== null) fs.rmSync(workingPartial, { force: true });
            return null;
          }
          fs.renameSync(partial, out);
          if (working !== undefined && workingFinal !== undefined && isFile(working.out) && !isFile(workingFinal)) {
            try {
              fs.renameSync(working.out, workingFinal);
              storage.ledger.note(workingFinal);
            } catch {
              fs.rmSync(working.out, { force: true });
            }
          }
          options.tell?.(1, 0);
          return { info, encoder: way.name, ms: Date.now() - began };
        } catch (error) {
          fs.rmSync(partial, { force: true });
          if (workingPartial !== null) fs.rmSync(workingPartial, { force: true });
          if (stop.signal.aborted) throw error;
          last = error;
          if (working !== undefined) {
            diag.warn("masters", `${options.what}: dual master+working encode on ${way.name} failed (${tools.saidOf(error).slice(0, 160)}); retrying master alone on ${way.name}`);
            continue;
          }
          diag.warn("masters", `${options.what}: its master on ${way.name} ${error instanceof NotVerified ? "didn't pass its check" : "failed"} (${tools.saidOf(error).slice(0, 200)})${way === X265 ? "" : "; made with libx265 instead"}`);
        }
      }
    }
    throw last instanceof Error ? last : new Error(String(last));
  } finally {
    card?.release();
    held.release();
    making.delete(id);
    options.signal?.removeEventListener("abort", onAbort);
  }
}

/**
 * Whether a master is worth keeping over its source: always when the rules changed its size or rate (they must hold),
 * else only when it's smaller (re-encoding the codec alone into a bigger file saves nothing).
 */
export function worthIt(source: Info, master: Info, made: Exclude<Plan, { skip: string }>): boolean {
  return made.shrunk || made.retimed || master.bytes < source.bytes;
}

/** "1080p 29.97 fps, 1.2 GB → 410 MB in 41 s on hevc_nvenc" for the log. */
export function said(source: Info, master: Info, made: Made): string {
  const gb = (bytes: number) => (bytes >= 1e9 ? `${(bytes / 1e9).toFixed(2)} GB` : `${Math.round(bytes / 1e6)} MB`);
  const fps = (rate: Rate) => (rate.den === 1 ? String(rate.num) : rateValue(rate).toFixed(2));
  return `${source.shownWidth}x${source.shownHeight} ${source.codec} ${fps(source.variable ? source.average : source.rate)} fps${source.variable ? " (variable)" : ""}, ${gb(source.bytes)} → ${master.width}x${master.height} hevc ${fps(master.rate)} fps, ${gb(master.bytes)} (${Math.round((master.bytes / Math.max(source.bytes, 1)) * 100)}%) in ${diag.human(made.ms)} on ${made.encoder}`;
}

// ---------------------------------------------------------------------------
// Landing an import's footage as its master.

/** Edit's own footage, never made a master by import (renders, sounds): what the agent, a voice-over or a clean imports. */
const MADE_HERE = new Set(["agent", "voice", "clean"]);

/** Whether an import from `origin` brings footage from outside Edit (made a master), not one of Edit's own renders. */
export const fromOutside = (origin: string): boolean => !MADE_HERE.has(origin);

/** A source on this Mac to land as its master. */
export interface Landing {
  /** The registry's source it's known by (`sha256:<hex>` of the source as it came, `youtube:<id>`): unchanged by its master. */
  source: string;
  /** Where the source would have been stored as it came (`edit/originals/<…>/<name>`): its master and source go beside it. */
  originalKey: string;
  /** The source's file here. */
  file: string;
  name: string;
  /** Where its master goes (its key's place in the cache, or a scratch folder its caller clears). */
  out: string;
  /** `file` is Edit's own (a download): moved to its place as the kept source, never copied. Else (someone's file) linked there, or sent from where it is. */
  own: boolean;
  /** The untouched source kept in R2 (an import's), or not (Edit's own render made smaller: a cleaned copy). */
  keep: boolean;
  /** The data folder, for the source's upload behind (cloud_media `uploadLater`). */
  home: string;
  cache: string;
  /** Optional path to also emit the 720p short-GOP H.264 working copy in the same FFmpeg decode pass (`local_first.ts`). */
  workingOut?: string;
  project?: string;
  tell?: Tell;
  signal?: AbortSignal;
}

/** A source landed as its master: the master's key, its file here, its size and its look. */
export interface Landed {
  key: string;
  path: string;
  size: number;
  info: Info;
}

/**
 * Makes `one`'s master and keeps its source (see the top), or null when it's stored as it came (`plan`'s skip, or a
 * master not `worthIt`). A master already at `out` (made by an earlier try) is taken as it is: one is only ever moved
 * there checked, and after its source's upload was noted in the job table. The source goes up behind the import under
 * its own key and record (`sourceKeyOf`, `sourceRecordOf`); this Mac's copy of it is let go by the cache once R2 holds
 * it (cache_cleanup.ts, `isSourceCopy`). Analysis made of the source here (a cleaned copy's transcript) is carried to
 * the master.
 */
export async function land(one: Landing): Promise<Landed | null> {
  const key = masterKeyOf(one.originalKey);
  if (isFile(one.out)) return { key, path: one.out, size: fs.statSync(one.out).size, info: await inspect(one.out, false, one.signal) };
  const info = await inspect(one.file, false, one.signal);
  const made = plan(info);
  if ("skip" in made) {
    diag.info("masters", `${one.name}: stored as it came (${made.skip})`);
    return null;
  }
  // Room for the master beside its source: at most about the source's size (its ceiling), asked off the thread.
  await storage.roomFirst(one.cache, info.bytes);
  const done = await madeOrAsItCame(one.name, one.signal, () => make(one.file, info, one.out, made, {
    what: one.name,
    ...(one.project === undefined ? {} : { project: one.project }),
    ...(one.tell === undefined ? {} : { tell: one.tell }),
    ...(one.signal === undefined ? {} : { signal: one.signal }),
    ...(one.workingOut === undefined ? {} : { workingOut: one.workingOut }),
    before: async (master) => {
      if (!worthIt(info, master, made)) {
        diag.info("masters", `${one.name}: stored as it came (its master came out at ${Math.round(master.bytes / 1e6)} MB, no smaller than the source's ${Math.round(info.bytes / 1e6)} MB)`);
        return false;
      }
      if (one.keep) keepSource(one, info);
      return true;
    },
  }));
  if (done === null) return null;
  cloudMedia.carryAnalysis(one.cache, one.file, one.out);
  storage.ledger.note(one.out);
  if (!one.keep && one.own) fs.rmSync(one.file, { force: true });
  diag.info("masters", `${one.name}: ${said(info, done.info, done)}`);
  return { key, path: one.out, size: done.info.bytes, info: done.info };
}

/**
 * A master is smaller footage, never the footage itself: one no encoder could make (or make to pass its check) leaves
 * the source stored as it came, as before masters, and the import goes on (Dec 10: three of JJ's files never came in,
 * each import failing again on every retry). Only a cancel ends the import.
 */
async function madeOrAsItCame(what: string, signal: AbortSignal | undefined, making: () => Promise<Made | null>): Promise<Made | null> {
  try {
    return await making();
  } catch (error) {
    if (signal?.aborted) throw error;
    diag.warn("masters", `${what}: stored as it came (no master: ${tools.saidOf(error).slice(0, 200)})`);
    return null;
  }
}

/**
 * `file` made a master at `out`, its source not kept (an excerpt cut from an original R2 keeps as it came, a cleaned
 * copy Edit rendered): the master's look, or null when `file` is stored as it came (`plan`'s skip, or not `worthIt`).
 */
export async function shrink(file: string, out: string, what: string, options: { project?: string; signal?: AbortSignal } = {}): Promise<Info | null> {
  const info = await inspect(file, false, options.signal);
  const made = plan(info);
  if ("skip" in made) return null;
  const done = await madeOrAsItCame(what, options.signal, () => make(file, info, out, made, { what, ...options, before: async (master) => worthIt(info, master, made) }));
  if (done === null) return null;
  diag.info("masters", `${what}: ${said(info, done.info, done)}`);
  return done.info;
}

/** Puts `one`'s source at its own key's place here (moved when Edit's own, else linked) and sends it up behind. */
function keepSource(one: Landing, info: Info): void {
  const key = sourceKeyOf(one.originalKey);
  const at = cloudMedia.localPath(one.cache, key);
  let file = one.file;
  if (file !== at) {
    fs.mkdirSync(parent(at)!, { recursive: true });
    try {
      if (one.own) fs.renameSync(file, at);
      else fs.linkSync(file, at);
      file = at;
    } catch {
      // Another disk (or there already): an own file is copied over (it's Edit's, and its folder may be cleared), someone's sent from where it is.
      if (isFile(at)) file = at;
      else if (one.own) {
        fs.copyFileSync(file, at);
        fs.rmSync(file, { force: true });
        file = at;
      }
    }
  }
  storage.ledger.note(file);
  cloudMedia.uploadLater(one.home, { file, source: sourceRecordOf(one.source), size: fs.statSync(file).size, duration: info.duration, originalKey: key, uploadOriginal: true, proxy: null, local: null, name: one.name });
}
