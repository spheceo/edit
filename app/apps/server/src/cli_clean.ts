// `edit clean detect|remove <video|project> [...]` — full parity with the `aks`
// CLI, working identically on standalone video files (directly via `edit-native`,
// no running server needed) and on Edit projects (through the running server).
// A project's clean runs here unless `--on <machine>` or `--anywhere` sends it to
// the farm (clean_farm.ts), as `edit export` does; `--wait` follows either the same
// way: its share done, chunks and time left, and where it runs.
// `--add-file <path>` (alias `--boxes`, #65) loads timed regions from a file instead of hundreds of `--add` flags (a
// tracked moving logo was 344 of them, a ~15 KB command line an agent's shell check wouldn't run): one region per line
// in `--add`'s syntax, blank lines and `#` comments skipped, or a JSON array of those strings or of objects in
// clean_footage's `add` shape ({box|bbox, start|from, end|to, method, id, kind}; kind "subs" or `=subs`: subtitles,
// filled letter by letter, #70). An error names the file and its line.

import * as fs from "node:fs";
import * as nodePath from "node:path";

import {
  cleanFile,
  detectFile,
  parsePreviewSpan,
  readState,
  verifyFiles,
  parseCleanDevice,
  parseCleanEncoder,
  parseCleanMethod,
  parseCustomRegionSpec,
  parseOverrideSpec,
  parseRangeSpec,
  type CleanProjectArgs,
  type CleanProjectItemResult,
  type CleanVerification,
  type ProjectDetectSummary,
} from "./clean.ts";
import { Answered, api, resolveProject, table } from "./cli_client.ts";
import {
  native,
  type CleanCustomRegion,
  type CleanDetection,
  type CleanDevice,
  type CleanEncoder,
  type CleanRemoveOptions,
  type CleanSmoothOptions,
  type CleanStats,
} from "./native/index.ts";
import * as tools from "./tools.ts";

export const USAGE = `edit clean — detect and remove burned-in subtitles, logos, and watermarks

USAGE
  edit clean detect <video|project> [--media <id|name>] [--force] [--json]
  edit clean remove <video|project> [flags] [--on <machine> | --anywhere] [--wait for a project]
  edit clean verify <video|project> [--media <id|name>] [-o <sheet.png>] [--json]

REMOVE FLAGS
  --media <id|name>            (project) Clean only this footage item
  --only <ids>                 Remove only these selectors (comma-separated: logo1,a3f9,subs, boxes)
  --keep <ids>                 Keep these selectors untouched
  --method <mode>              auto (scene-adaptive), texture, smooth, math, inpaint, keep (default: auto)
  --use <sel:method>           Per-detection override (repeatable: logo:math, subs:texture)
  --range <[sel@]a-b=method>   Time-range override (repeatable: 0:48-0:55=smooth, subs1@0:50-0:55=keep)
  --add <box[@a-b][=method]>   Manual region (repeatable: 0.1,0.8,0.9,0.95@0:48-0:55=smooth);
                               =subs for subtitles in it, filled letter by letter (0.1,0.8,0.9,0.95@1:02-1:05=subs);
                               =track for a moving-logo seed (0.1,0.1,0.2,0.18@1:02=track)
  --track <box[@a[-b]]>        Moving-logo seed, followed through the video into timed boxes
  --add-file <path>            Manual regions from a file (alias --boxes): one --add per line (# comments),
                               or a JSON array of them or of {box, start, end, method} objects
  --model <name|path>          Neural model name (a1-lumen) or .aksin file path
  --subs-expand <px>           Extra outward expansion (px) on subtitle span boxes (default: auto plate)
  --smooth-expand <px>         Fill mask expansion at 540p ref (default: 3)
  --smooth-feather <px>        Fill edge feather width at 540p ref (default: 16)
  --smooth-border-blur <px>    Fill border pre-blur radius at 540p ref (default: 3)
  --smooth-temporal <frames>   Fill temporal radius, 0 = off (default: 2)
  --texture-radius <px>        Texture-transfer detail radius at 540p ref (default: 8)
  --texture-strength <0..100>  Texture-transfer strength percentage (default: 90)
  --chunk-seconds <secs>       Chunk length for cached re-cleaning (default: 15)
  --threads <n>                Worker threads, 0 = auto (default: 0)
  --device <mode>              Compute backend: auto (GPU default), gpu, or cpu (default: auto)
  --encoder <profile>          Chunk encoder: hw-nvenc, hw-videotoolbox, or sw-x264
  --reset                      (project) Replace previously saved overrides instead of merging
  --preview                    Clean only the simple --range a-b stretch into a copy, with a before/after sheet;
                               the original media is never replaced
  --on <machine>               (project) Clean on that machine of yours (the farm), imported here as it ends
  --anywhere                   (project) Clean on whichever free machine of yours finishes first
  -o, --output <file>          (standalone file) Output path (default: <video>.clean.mp4)
  -y, --yes                    (standalone file) Overwrite existing output
  --json                       Print JSON output`;

/**
 * How long `edit clean detect <project>` waits for the server's answer: detection runs in the call and ends with its
 * detections (Dec 5, #69: 7–13 min a project on an M1, and the CLI gave up first, at `api`'s 10 min, then 5). The
 * server keeps what it found either way, so a run after a give-up answers at once.
 */
const DETECT_MS = 2 * 3600_000;

/** How long `--wait` waits on an Edit that restarted under it (an update takes well under a minute). */
export const RESTART_WAIT_MS = 10 * 60_000;

/**
 * `--wait`: the project's clean job followed by its ticket to its end, its items. Edit restarting under it (an update:
 * #72) carries the clean on under the same ticket, so the wait goes on through it: a connection that fails or a 5xx
 * (the old server shutting down, the new one starting) is waited out until Edit answers again or `RESTART_WAIT_MS`
 * passes without an answer; an answer of 4xx from a running Edit (the job gone, the project gone) ends it.
 */
export async function followClean(
  status: () => Promise<CleanStatus>,
  started: { key: string; ticket?: string },
  said: (job: CleanStatus) => void,
  pause: (ms: number) => Promise<void> = (ms) => Bun.sleep(ms),
  now: () => number = Date.now,
): Promise<CleanProjectItemResult[]> {
  let away: number | null = null;
  for (;;) {
    let job: CleanStatus;
    try {
      job = await status();
      away = null;
    } catch (error) {
      if (error instanceof Answered && error.status < 500) throw error;
      away ??= now();
      if (now() - away > RESTART_WAIT_MS) throw new Error(`Edit hasn't answered for ${Math.round(RESTART_WAIT_MS / 60_000)} minutes: edit jobs shows the clean once it's back`);
      console.error(`${started.key} · Edit is restarting; the clean carries on once it's back`);
      await pause(2000);
      continue;
    }
    if (job.args.ticket !== started.ticket) {
      // How it went, when it ended before the run now in the row (`previous`: an Edit from before Dec 10).
      const previous = (job.args.ended ?? []).find((one) => one.ticket === started.ticket) ?? job.args.previous;
      if (previous !== undefined && previous.ticket === started.ticket) {
        if (previous.state === "failed") throw new Error(previous.error ?? "the clean failed");
        return previous.items ?? [];
      }
      const waiting = (job.args.queue ?? []).some((one) => one.ticket === started.ticket);
      if (!waiting) throw new Error("clean job was replaced");
      said(job);
      await pause(2000);
      continue;
    }
    if (job.state === "done") return job.args.items ?? [];
    // A farm clean whose task can't be followed now (signed out, Convex down) waits, and is followed again by itself.
    if (job.state !== "running" && job.state !== "waiting") throw new Error(job.error ?? `clean job ${job.state}`);
    said(job);
    await pause(2000);
  }
}

/** `/clean/start`'s answer: its job, its ticket, the options each footage is cleaned with, and its farm task when sent there. */
type StartAnswer = { key: string; ticket?: string; queued?: boolean; options?: unknown; items?: CleanProjectItemResult[]; task?: { shortId: string; state: string; machine: string | null; why: string | null } };
type CleanEnded = { ticket?: string; items?: CleanProjectItemResult[]; state?: string; error?: string };
/** `/clean/status`'s answer: the project's clean job (a farm clean's notes where it runs, or why it waits). */
export type CleanStatus = {
  state: string;
  error?: string;
  chunks?: { done: number; total: number };
  eta_s?: number;
  args: { ticket?: string; percent?: number; items?: CleanProjectItemResult[]; queue?: { ticket?: string }[]; previous?: CleanEnded; ended?: CleanEnded[]; task?: string; short?: string; machine?: string | null; why?: string | null };
};

/** What started, in a line: its job and options, and where a farm clean went (or why it waits). */
export function startedLine(started: StartAnswer): string {
  const task = started.task;
  const farm = task === undefined ? "" : ` · on the farm as ${task.shortId}: ${task.machine !== null ? `on ${task.machine}` : (task.why ?? task.state)}`;
  const queued = started.queued === true ? "queued behind the clean running" : JSON.stringify(started.options);
  return `${started.key}${farm} · ${queued}`;
}

/** A clean's progress in a line, here or on the farm: its share done, chunks and time left, and a farm clean's machine or why it waits. */
export function statusLine(job: CleanStatus): string {
  const chunks = job.chunks ? ` · ${job.chunks.done} of ${job.chunks.total} chunks` : "";
  const remaining = job.eta_s !== undefined ? ` · about ${Math.max(1, Math.round(job.eta_s / 60))} min left` : "";
  const where = job.args.task === undefined ? "" : job.args.machine ? ` · on ${job.args.machine}` : job.args.why ? ` · ${job.args.why}` : " · waiting for a machine";
  return `${job.args.percent ?? 0}%${chunks}${remaining}${where}`;
}

/** `--add-file`'s regions: a line each in `--add`'s syntax, or a JSON array of those or of `add` objects; errors name the file and line. */
export function regionsFromFile(file: string): CleanCustomRegion[] {
  let text: string;
  try {
    text = fs.readFileSync(file, "utf8");
  } catch (error) {
    throw new Error(`--add-file ${file}: ${error instanceof Error ? error.message : String(error)}`);
  }
  const out: CleanCustomRegion[] = [];
  if (text.trimStart().startsWith("[")) {
    let items: unknown;
    try {
      items = JSON.parse(text);
    } catch (error) {
      throw new Error(`${file}: not a JSON array (${error instanceof Error ? error.message : String(error)})`);
    }
    if (!Array.isArray(items)) throw new Error(`${file}: not a JSON array`);
    const lines = itemLines(text);
    items.forEach((item, index) => {
      try {
        out.push(regionOf(item));
      } catch (error) {
        throw new Error(`${file}:${lines[index] ?? 1}: ${error instanceof Error ? error.message : String(error)}`);
      }
    });
  } else {
    text.split(/\r?\n/u).forEach((line, index) => {
      const spec = line.replace(/#.*$/u, "").trim();
      if (spec === "") return;
      try {
        out.push(parseCustomRegionSpec(spec));
      } catch (error) {
        throw new Error(`${file}:${index + 1}: ${error instanceof Error ? error.message : String(error)}`);
      }
    });
  }
  if (out.length === 0) throw new Error(`${file}: no regions in it`);
  return out;
}

/** One region of a JSON `--add-file`: an `--add` string, or an object in clean_footage's `add` shape, checked as `--add` checks one. */
function regionOf(item: unknown): CleanCustomRegion {
  if (typeof item === "string") return parseCustomRegionSpec(item);
  if (typeof item !== "object" || item === null) throw new Error(`expected an --add string or {box, start, end, method}, got ${JSON.stringify(item)}`);
  const rec = item as Record<string, unknown>;
  const box = rec.box ?? rec.bbox;
  if (!Array.isArray(box)) throw new Error("needs box: [x0, y0, x1, y1]");
  const time = (value: unknown, name: string): string | null => {
    if (value == null) return null;
    if (typeof value === "number" || typeof value === "string") return String(value);
    throw new Error(`${name} is seconds or mm:ss, got ${JSON.stringify(value)}`);
  };
  const start = time(rec.start ?? rec.from, "start");
  const end = time(rec.end ?? rec.to, "end");
  if ((start === null) !== (end === null) && rec.kind !== "track") throw new Error("needs both start and end, or neither (a track may give start alone)");
  if (rec.method != null && typeof rec.method !== "string") throw new Error(`method is a name, got ${JSON.stringify(rec.method)}`);
  if (rec.kind != null && rec.kind !== "subs" && rec.kind !== "track") throw new Error(`kind is "subs", "track" or left out, got ${JSON.stringify(rec.kind)}`);
  if (rec.kind === "subs" && rec.method != null) throw new Error('kind "subs" fills its letters as found subtitles are: no method with it');
  if (rec.kind === "track" && rec.method != null) throw new Error('kind "track" follows a moving logo: no method with it');
  const timed = start === null ? "" : rec.kind === "track" && end === null ? `@${start}` : `@${start}-${end}`;
  const method = rec.kind === "subs" ? "=subs" : rec.kind === "track" ? "=track" : rec.method == null ? "" : `=${rec.method}`;
  const region = parseCustomRegionSpec(`${box.map((n) => (typeof n === "number" || typeof n === "string" ? String(n) : "?")).join(",")}${timed}${method}`);
  return typeof rec.id === "string" ? { ...region, id: rec.id } : region;
}

/** The line each top-level item of a JSON array starts on (1-based). */
function itemLines(text: string): number[] {
  const out: number[] = [];
  let line = 1;
  let depth = 0;
  let quoted = false;
  let escaped = false;
  let expecting = false;
  for (const char of text) {
    if (char === "\n") line++;
    if (quoted) {
      if (escaped) escaped = false;
      else if (char === "\\") escaped = true;
      else if (char === '"') quoted = false;
      continue;
    }
    if (depth === 1 && expecting && !/\s/u.test(char) && char !== "]") {
      out.push(line);
      expecting = false;
    }
    if (char === '"') quoted = true;
    else if (char === "[" || char === "{") {
      depth++;
      if (depth === 1) expecting = true;
    } else if (char === "]" || char === "}") depth--;
    else if (char === "," && depth === 1) expecting = true;
  }
  return out;
}

function splitComma(raw: string): string[] {
  return raw
    .split(",")
    .map((s) => s.trim())
    .filter(Boolean);
}

function fmtTime(s: number): string {
  const m = Math.floor(s / 60);
  const rem = s - m * 60;
  return `${m}:${rem < 10 ? "0" : ""}${rem.toFixed(1)}`;
}

function formatDetections(detections: CleanDetection[]): string {
  if (detections.length === 0) return "No overlays or burned-in subtitles detected.";
  return table(
    detections.map((d) => ({
      id: d.id,
      hash: d.hash,
      kind: d.kind,
      box: `${d.bbox[0]},${d.bbox[1]},${d.bbox[2]},${d.bbox[3]}`,
      spans:
        d.spans.length === 0
          ? "static"
          : `${d.spans.length} (${fmtTime(d.spans[0]!.start)}–${fmtTime(d.spans[d.spans.length - 1]!.end)})`,
      text: d.text.slice(0, 48),
    })),
    ["id", "hash", "kind", "box", "spans", "text"],
  );
}

function ensureStandaloneNative(): void {
  const home = process.env.EDIT_HOME ?? nodePath.join(process.env.HOME ?? ".", ".edit");
  native().init({
    home,
    cacheDir: nodePath.join(home, "cache"),
    ffmpeg: tools.ffmpeg(),
    ffprobe: tools.ffprobe(),
    log: () => {},
  });
}

export async function run(args: string[]): Promise<void> {
  const sub = args[0];
  if (sub === undefined || sub === "-h" || sub === "--help" || sub === "help") {
    console.log(USAGE);
    return;
  }
  if (sub !== "detect" && sub !== "remove" && sub !== "verify") {
    throw new Error(`unknown clean subcommand '${sub}' (use 'edit clean detect', 'edit clean remove' or 'edit clean verify')`);
  }

  let targetArg: string | undefined;
  let media: string | undefined;
  let output: string | undefined;
  let model: string | undefined;
  let force = false;
  let overwrite = false;
  let reset = false;
  let wait = false;
  let on: string | undefined;
  let anywhere = false;
  let asJson = false;
  let preview = false;
  let chunkSeconds: number | undefined;
  let subsExpand: number | undefined;
  let threads: number | undefined;
  let device: CleanDevice | undefined;
  let encoder: CleanEncoder | undefined;
  let method: CleanRemoveOptions["method"];
  const only: string[] = [];
  const keep: string[] = [];
  const overrides: NonNullable<CleanRemoveOptions["overrides"]> = [];
  const ranges: NonNullable<CleanRemoveOptions["range_overrides"]> = [];
  const rangeSpecs: string[] = [];
  const customRegions: NonNullable<CleanRemoveOptions["custom_regions"]> = [];
  const smooth: CleanSmoothOptions = {};

  const need = (i: number, flag: string): string => {
    const v = args[i + 1];
    if (v === undefined) throw new Error(`${flag} requires a value`);
    return v;
  };

  for (let i = 1; i < args.length; i++) {
    const a = args[i]!;
    if (a === "-h" || a === "--help") {
      console.log(USAGE);
      return;
    }
    if (a === "--wait") {
      wait = true;
    } else if (a === "--on") {
      on = need(i++, a);
    } else if (a === "--anywhere") {
      anywhere = true;
    } else if (a === "--json") {
      asJson = true;
    } else if (a === "--preview") {
      preview = true;
    } else if (a === "--force") {
      force = true;
    } else if (a === "-y" || a === "--yes") {
      overwrite = true;
    } else if (a === "--reset") {
      reset = true;
    } else if (a === "--media") {
      media = need(i++, a);
    } else if (a === "-o" || a === "--output") {
      output = need(i++, a);
    } else if (a === "--model") {
      model = need(i++, a);
    } else if (a === "--only") {
      only.push(...splitComma(need(i++, a)));
    } else if (a === "--keep") {
      keep.push(...splitComma(need(i++, a)));
    } else if (a === "--method") {
      method = parseCleanMethod(need(i++, a));
    } else if (a === "--use") {
      for (const part of splitComma(need(i++, a))) overrides.push(parseOverrideSpec(part));
    } else if (a === "--range") {
      rangeSpecs.push(...splitComma(need(i++, a)));
    } else if (a === "--add") {
      customRegions.push(parseCustomRegionSpec(need(i++, a)));
    } else if (a === "--track") {
      const spec = need(i++, a);
      customRegions.push(parseCustomRegionSpec(spec.includes("=") ? spec : `${spec}=track`));
    } else if (a === "--add-file" || a === "--boxes") {
      customRegions.push(...regionsFromFile(need(i++, a)));
    } else if (a === "--subs-expand") {
      const raw = need(i++, a);
      const val = Number(raw);
      if (!Number.isFinite(val) || val < 0) throw new Error(`invalid --subs-expand '${raw}' (expected non-negative pixels)`);
      subsExpand = Math.round(val);
    } else if (a === "--smooth-expand") {
      smooth.expand = Number(need(i++, a));
    } else if (a === "--smooth-feather") {
      smooth.feather = Number(need(i++, a));
    } else if (a === "--smooth-border-blur") {
      smooth.border_blur = Number(need(i++, a));
    } else if (a === "--smooth-temporal") {
      smooth.temporal_radius = Number(need(i++, a));
    } else if (a === "--texture-radius") {
      smooth.texture_radius = Number(need(i++, a));
    } else if (a === "--texture-strength") {
      smooth.texture_strength = Number(need(i++, a));
    } else if (a === "--chunk-seconds") {
      chunkSeconds = Number(need(i++, a));
    } else if (a === "--threads") {
      threads = Number(need(i++, a));
    } else if (a === "--device") {
      device = parseCleanDevice(need(i++, a));
    } else if (a === "--encoder") {
      encoder = parseCleanEncoder(need(i++, a));
    } else if (a.startsWith("-")) {
      throw new Error(`unknown flag '${a}' (see 'edit clean --help')`);
    } else if (targetArg === undefined) {
      targetArg = a;
    } else {
      throw new Error(`unexpected argument '${a}'`);
    }
  }

  if (targetArg === undefined) {
    throw new Error(`usage: edit clean ${sub} <video|project>`);
  }

  const previewSpans: [number, number][] = [];
  for (const raw of rangeSpecs) {
    if (preview && !raw.includes("=")) previewSpans.push(parsePreviewSpan(raw));
    else ranges.push(parseRangeSpec(raw));
  }
  if (preview && sub !== "remove") throw new Error("--preview is for edit clean remove");
  if (preview && previewSpans.length !== 1) throw new Error("--preview needs one simple --range <start>-<end>");
  if (preview && wait) throw new Error("--preview answers when its short clean ends; no --wait with it");

  const isLocalFile = fs.existsSync(targetArg) && fs.statSync(targetArg).isFile();

  if (wait && (isLocalFile || sub !== "remove")) throw new Error("--wait is for removing overlays from a project");
  if ((on !== undefined || anywhere) && (isLocalFile || sub !== "remove")) throw new Error("--on and --anywhere are for removing overlays from a project");
  if (on !== undefined && anywhere) throw new Error("--on names one machine and --anywhere any free one: give one of them");
  if (sub === "verify") {
    if (isLocalFile) {
      ensureStandaloneNative();
      const abs = nodePath.resolve(targetArg);
      const parsed = nodePath.parse(abs);
      const cleaned = nodePath.join(parsed.dir, `${parsed.name}.clean.mp4`);
      if (!fs.existsSync(cleaned)) throw new Error(`${cleaned} doesn't exist: clean the video first (its default output is what verify reads)`);
      const sheet = nodePath.resolve(output ?? nodePath.join(parsed.dir, `${parsed.name}.verify.png`));
      const verified = await verifyFiles(abs, cleaned, sheet, readState(abs)?.detections ?? []);
      if (asJson) console.log(JSON.stringify(verified, null, 2));
      else printVerification(verified);
      return;
    }
    const project = await resolveProject(targetArg);
    const { items } = await api<{ items: (CleanVerification & { mediaId: string; cleanedMediaId: string; name: string })[] }>(
      "POST",
      `/api/projects/${encodeURIComponent(project.id)}/clean/verify`,
      { ...(media !== undefined ? { media } : {}) },
      DETECT_MS,
    );
    if (asJson) console.log(JSON.stringify(items, null, 2));
    else for (const item of items) {
      console.log(`
${item.name} (${item.mediaId} -> ${item.cleanedMediaId})`);
      printVerification(item);
    }
    return;
  }

  if (sub === "detect") {
    if (isLocalFile) {
      ensureStandaloneNative();
      const abs = nodePath.resolve(targetArg);
      const out = await detectFile(abs, { force });
      if (asJson) {
        console.log(JSON.stringify(out, null, 2));
      } else {
        console.log(`${nodePath.basename(abs)} (${out.width}×${out.height}, ${out.duration.toFixed(1)} s)`);
        console.log(formatDetections(out.detections));
      }
      return;
    }

    const project = await resolveProject(targetArg);
    const { items } = await api<{ items: ProjectDetectSummary[] }>(
      "POST",
      `/api/projects/${encodeURIComponent(project.id)}/clean/detect`,
      { ...(media !== undefined ? { media } : {}), force },
      DETECT_MS,
    );
    if (asJson) {
      console.log(JSON.stringify(items, null, 2));
    } else {
      for (const item of items) {
        console.log(`\n${item.name} (${item.mediaId}) · ${item.width}×${item.height} · ${item.duration.toFixed(1)} s`);
        console.log(formatDetections(item.detections));
      }
    }
    return;
  }

  // `remove`
  const hasSmooth = Object.keys(smooth).length > 0;
  if (isLocalFile) {
    ensureStandaloneNative();
    const abs = nodePath.resolve(targetArg);
    const parsed = nodePath.parse(abs);
    const outPath = nodePath.resolve(output ?? nodePath.join(parsed.dir, `${parsed.name}.${preview ? "preview" : "clean"}.mp4`));
    if (outPath === abs) throw new Error("refusing to overwrite the input video");
    if (fs.existsSync(outPath) && !overwrite) {
      throw new Error(`${outPath} already exists (use -y to overwrite)`);
    }
    const opts: CleanRemoveOptions = {
      only,
      keep,
      method: method ?? "auto",
      overrides,
      range_overrides: ranges,
      custom_regions: customRegions,
      ...(hasSmooth ? { smooth } : {}),
      ...(subsExpand !== undefined ? { subs_expand: subsExpand } : {}),
      ...(model !== undefined ? { model } : {}),
      ...(threads !== undefined ? { threads } : {}),
      ...(device !== undefined ? { device } : {}),
    };
    const out = await cleanFile(abs, outPath, opts, {
      chunkSeconds,
      encoder,
      ...(preview ? { used: [previewSpans[0]!], remember: false as const } : {}),
      onProgress: asJson
        ? undefined
        : (p) => process.stderr.write(`\rcleaning… ${Math.round(p * 100)}%`),
    });
    if (!asJson) process.stderr.write("\r\x1b[K");
    if (preview) {
      const sheet = outPath.replace(/\.[^.]+$/u, "") + ".png";
      const verified = await verifyFiles(abs, outPath, sheet, readState(abs)?.detections ?? [], false, out, previewSpans[0]);
      if (asJson) console.log(JSON.stringify({ ...out, sheet, windows: verified.windows }, null, 2));
      else {
        console.log(`✓ preview saved ${out.output}; the original is unchanged`);
        console.log(`Before/after sheet: ${verified.sheet}`);
      }
    } else if (asJson) {
      console.log(JSON.stringify(out, null, 2));
    } else {
      const s = out.stats;
      const hw = [out.backend, out.encoder].filter(Boolean).join(" · ");
      console.log(
        `✓ saved ${out.output} (${hw ? `${hw} | ` : ""}${out.chunks_total} chunks: ${out.chunks_cleaned} cleaned, ${out.chunks_reused} cached, ${out.chunks_copied} untouched | inpaint=${s.inpaint} texture=${s.texture} smooth=${s.smooth} math=${s.math} kept=${s.kept})`,
      );
      for (const line of regionLines(s)) console.log(`  ${line}`);
    }
    return;
  }

  const project = await resolveProject(targetArg);
  const body: CleanProjectArgs = {
    ...(media !== undefined ? { media } : {}),
    ...(only.length > 0 ? { only } : {}),
    ...(keep.length > 0 ? { keep } : {}),
    ...(method !== undefined ? { method } : {}),
    ...(overrides.length > 0 ? { overrides } : {}),
    ...(ranges.length > 0 ? { ranges } : {}),
    ...(customRegions.length > 0 ? { add: customRegions } : {}),
    ...(hasSmooth ? { smooth } : {}),
    ...(subsExpand !== undefined ? { subsExpand } : {}),
    ...(model !== undefined ? { model } : {}),
    ...(threads !== undefined ? { threads } : {}),
    ...(device !== undefined ? { device } : {}),
    ...(encoder !== undefined ? { encoder } : {}),
    ...(chunkSeconds !== undefined ? { chunkSeconds } : {}),
    reset,
  };
  const route = `/api/projects/${encodeURIComponent(project.id)}/clean`;
  if (preview) {
    if (on !== undefined || anywhere) throw new Error("--preview cleans its short stretch here; no --on or --anywhere with it");
    const made = await api<{ mediaId: string; name: string; file: string; sheet: string }>("POST", route + "/preview", { ...body, span: previewSpans[0] }, DETECT_MS);
    console.log(asJson ? JSON.stringify(made) : `✓ preview saved ${made.file}
Before/after sheet: ${made.sheet}
The project's media is unchanged.`);
    return;
  }
  const started = await api<StartAnswer>("POST", route + "/start", { ...body, ...(on !== undefined ? { on } : {}), ...(anywhere ? { anywhere: true } : {}) });
  if (!wait || !started.ticket) {
    console.log(asJson ? JSON.stringify(started) : started.ticket ? startedLine(started) : "Nothing to clean.");
    return;
  }
  console.error(startedLine(started));
  const items = await followClean(() => api<CleanStatus>("GET", route + "/status"), started, (job) => console.error(`${started.key} · ${statusLine(job)}`));
  if (asJson) {
    console.log(JSON.stringify(items, null, 2));
  } else if (items.length === 0) {
    console.log("Nothing to clean.");
  } else {
    for (const item of items) {
      const s = item.stats;
      console.log(
        `✓ ${item.name} -> ${item.cleanedMediaId} (${item.clipsUpdated} clip${item.clipsUpdated === 1 ? "" : "s"} updated | ${item.chunksTotal} chunks: ${item.chunksCleaned} cleaned, ${item.chunksReused} cached, ${item.chunksCopied} untouched${item.chunksUnused ? `, ${item.chunksUnused} not played so left as they are` : ""} | inpaint=${s.inpaint} texture=${s.texture} smooth=${s.smooth} math=${s.math} kept=${s.kept})`,
      );
      for (const line of regionLines(s)) console.log(`  ${line}`);
      // What the clean skipped or touched besides (a detection cropped out by a zoom, stills grabbed again, effects gone stale).
      for (const note of item.notes ?? []) console.log(`  ${note}`);
    }
  }
}

function printVerification(verified: CleanVerification): void {
  console.log(`Before/after sheet: ${verified.sheet}`);
  if (verified.windows.length === 0) {
    console.log("No text or logos found in the cleaned copy.");
    return;
  }
  console.log("Still showing in the cleaned copy:");
  for (const one of verified.windows) console.log(`  ${one.id} (${one.kind}) ${fmtTime(one.from)}–${fmtTime(one.to)}${one.text === "" ? "" : `: ${one.text}`}`);
}

/** One line per overlay: how its frames were filled ("logo1: inpaint=40 smooth=1200"), so a bad pick on one box shows (#68). */
export function regionLines(s: CleanStats): string[] {
  return Object.entries(s.regions ?? {}).map(([id, r]) => {
    const parts = (["inpaint", "texture", "smooth", "math"] as const).filter((k) => r[k] > 0).map((k) => `${k}=${r[k]}`);
    return `${id}: ${parts.join(" ") || "nothing filled"}`;
  });
}
