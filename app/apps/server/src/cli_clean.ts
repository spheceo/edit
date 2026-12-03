// `edit clean detect|remove <video|project> [...]` — full parity with the `aks`
// CLI, working identically on standalone video files (directly via `edit-native`,
// no running server needed) and on Edit projects (through the running server).
// A project's clean runs here unless `--on <machine>` or `--anywhere` sends it to
// the farm (clean_farm.ts), as `edit export` does; `--wait` follows either the same
// way: its share done, chunks and time left, and where it runs.

import * as fs from "node:fs";
import * as nodePath from "node:path";

import {
  cleanFile,
  detectFile,
  parseCleanDevice,
  parseCleanEncoder,
  parseCleanMethod,
  parseCustomRegionSpec,
  parseOverrideSpec,
  parseRangeSpec,
  type CleanProjectArgs,
  type CleanProjectItemResult,
  type ProjectDetectSummary,
} from "./clean.ts";
import { api, resolveProject, table } from "./cli_client.ts";
import {
  native,
  type CleanDetection,
  type CleanDevice,
  type CleanEncoder,
  type CleanRemoveOptions,
  type CleanSmoothOptions,
} from "./native/index.ts";
import * as tools from "./tools.ts";

export const USAGE = `edit clean — detect and remove burned-in subtitles, logos, and watermarks

USAGE
  edit clean detect <video|project> [--media <id|name>] [--force] [--json]
  edit clean remove <video|project> [flags] [--on <machine> | --anywhere] [--wait for a project]

REMOVE FLAGS
  --media <id|name>            (project) Clean only this footage item
  --only <ids>                 Remove only these selectors (comma-separated: logo1,a3f9,subs)
  --keep <ids>                 Keep these selectors untouched
  --method <mode>              auto (scene-adaptive), texture, smooth, math, inpaint, keep (default: auto)
  --use <sel:method>           Per-detection override (repeatable: logo:math, subs:texture)
  --range <[sel@]a-b=method>   Time-range override (repeatable: 0:48-0:55=smooth, subs1@0:50-0:55=keep)
  --add <box[@a-b][=method]>   Manual region (repeatable: 0.1,0.8,0.9,0.95@0:48-0:55=smooth)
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
  --on <machine>               (project) Clean on that machine of yours (the farm), imported here as it ends
  --anywhere                   (project) Clean on whichever free machine of yours finishes first
  -o, --output <file>          (standalone file) Output path (default: <video>.clean.mp4)
  -y, --yes                    (standalone file) Overwrite existing output
  --json                       Print JSON output`;

/** `/clean/start`'s answer: its job, its ticket, the options each footage is cleaned with, and its farm task when sent there. */
type StartAnswer = { key: string; ticket?: string; options?: unknown; items?: CleanProjectItemResult[]; task?: { shortId: string; state: string; machine: string | null; why: string | null } };
/** `/clean/status`'s answer: the project's clean job (a farm clean's notes where it runs, or why it waits). */
export type CleanStatus = {
  state: string;
  error?: string;
  chunks?: { done: number; total: number };
  eta_s?: number;
  args: { ticket?: string; percent?: number; items?: CleanProjectItemResult[]; task?: string; short?: string; machine?: string | null; why?: string | null };
};

/** What started, in a line: its job and options, and where a farm clean went (or why it waits). */
export function startedLine(started: StartAnswer): string {
  const task = started.task;
  const farm = task === undefined ? "" : ` · on the farm as ${task.shortId}: ${task.machine !== null ? `on ${task.machine}` : (task.why ?? task.state)}`;
  return `${started.key}${farm} · ${JSON.stringify(started.options)}`;
}

/** A clean's progress in a line, here or on the farm: its share done, chunks and time left, and a farm clean's machine or why it waits. */
export function statusLine(job: CleanStatus): string {
  const chunks = job.chunks ? ` · ${job.chunks.done} of ${job.chunks.total} chunks` : "";
  const remaining = job.eta_s !== undefined ? ` · about ${Math.max(1, Math.round(job.eta_s / 60))} min left` : "";
  const where = job.args.task === undefined ? "" : job.args.machine ? ` · on ${job.args.machine}` : job.args.why ? ` · ${job.args.why}` : " · waiting for a machine";
  return `${job.args.percent ?? 0}%${chunks}${remaining}${where}`;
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
  if (sub !== "detect" && sub !== "remove") {
    throw new Error(`unknown clean subcommand '${sub}' (use 'edit clean detect' or 'edit clean remove')`);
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
  const customRegions: NonNullable<CleanRemoveOptions["custom_regions"]> = [];
  const smooth: CleanSmoothOptions = {};

  const need = (i: number, flag: string): string => {
    const v = args[i + 1];
    if (v === undefined) throw new Error(`${flag} requires a value`);
    return v;
  };

  for (let i = 1; i < args.length; i++) {
    const a = args[i]!;
    if (a === "--wait") {
      wait = true;
    } else if (a === "--on") {
      on = need(i++, a);
    } else if (a === "--anywhere") {
      anywhere = true;
    } else if (a === "--json") {
      asJson = true;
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
      for (const part of splitComma(need(i++, a))) ranges.push(parseRangeSpec(part));
    } else if (a === "--add") {
      customRegions.push(parseCustomRegionSpec(need(i++, a)));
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

  const isLocalFile = fs.existsSync(targetArg) && fs.statSync(targetArg).isFile();

  if (wait && (isLocalFile || sub !== "remove")) throw new Error("--wait is for removing overlays from a project");
  if ((on !== undefined || anywhere) && (isLocalFile || sub !== "remove")) throw new Error("--on and --anywhere are for removing overlays from a project");
  if (on !== undefined && anywhere) throw new Error("--on names one machine and --anywhere any free one: give one of them");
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
    const outPath = nodePath.resolve(output ?? nodePath.join(parsed.dir, `${parsed.name}.clean.mp4`));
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
      onProgress: asJson
        ? undefined
        : (p) => process.stderr.write(`\rcleaning… ${Math.round(p * 100)}%`),
    });
    if (!asJson) process.stderr.write("\r\x1b[K");
    if (asJson) {
      console.log(JSON.stringify(out, null, 2));
    } else {
      const s = out.stats;
      const hw = [out.backend, out.encoder].filter(Boolean).join(" · ");
      console.log(
        `✓ saved ${out.output} (${hw ? `${hw} | ` : ""}${out.chunks_total} chunks: ${out.chunks_cleaned} cleaned, ${out.chunks_reused} cached, ${out.chunks_copied} untouched | inpaint=${s.inpaint} texture=${s.texture} smooth=${s.smooth} math=${s.math} kept=${s.kept})`,
      );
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
  const started = await api<StartAnswer>("POST", route + "/start", { ...body, ...(on !== undefined ? { on } : {}), ...(anywhere ? { anywhere: true } : {}) });
  if (!wait || !started.ticket) {
    console.log(asJson ? JSON.stringify(started) : started.ticket ? startedLine(started) : "Nothing to clean.");
    return;
  }
  console.error(startedLine(started));
  let items: CleanProjectItemResult[];
  for (;;) {
    const job = await api<CleanStatus>("GET", route + "/status");
    if (job.args.ticket !== started.ticket) throw new Error("clean job was replaced");
    if (job.state === "done") { items = job.args.items ?? []; break; }
    // A farm clean whose task can't be followed now (signed out, Convex down) waits, and is followed again by itself.
    if (job.state !== "running" && job.state !== "waiting") throw new Error(job.error ?? `clean job ${job.state}`);
    console.error(`${started.key} · ${statusLine(job)}`);
    await Bun.sleep(2000);
  }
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
    }
  }
}
