// bun scripts/bench/summary.ts <pairs output>. Per-run values followed by
// medians across runs. CPU = observed process CPU time / wall time (one core = 100%).
// Children born and gone between samples are missing from CPU and footprint.
import { readFileSync } from "node:fs";
import { join } from "node:path";

const dir = process.argv[2];
const read = (name: string) => readFileSync(join(dir, name), "utf8").trim();
const median = (values: number[]) => {
  const sorted = values.filter(Number.isFinite).sort((a, b) => a - b);
  return (sorted[Math.floor(sorted.length / 2)] + sorted[Math.floor((sorted.length - 1) / 2)]) / 2;
};
const mib = 1024 ** 2;
function one(id: string) {
  const rows = read(id + ".jsonl").split("\n").map(line => JSON.parse(line));
  const cells = JSON.parse(read(id + ".cells.json"));
  const marks = rows.filter(r => r.stats);
  const at = (phase: string) => marks.find(r => r.phase === phase);
  const end = marks.find(r => r.phase === "reopen" || r.phase === "done");
  if (!end || !at("idle") || !rows.some(r => r.frames === 300) || end.ms - at("idle").ms < 119900) throw Error("Incomplete run " + id);
  const samples = rows.filter(r => r.processes && r.ms < end.ms);
  const player = at("scrub").stats.nativeFrames;
  const draws = rows.find(r => r.draws)?.draws;
  const result: Record<string, number> = {
    launchMs: at("open").ms, openMs: at("ready").ms - at("open").ms,
    playMs: at("scrub").ms - at("play").ms, advanced: at("scrub").stats.at - at("play").stats.at,
    played: player.played, skipped: player.playedSkipped, starved: player.starved,
    slow: player.playedSlow, drawP50: player.drawMs.p50, drawP90: player.drawMs.p90,
    failedDraws: at("export").stats.nativeFrames.failed,
    traceAvailable: Number(!!draws), repeatFailed: Number(!!at("failed")),
    scrubMs: at("export").ms - at("scrub").ms, seen: at("export").stats.seen,
    exportMs: at("close").ms - at("export").ms, exportBytes: rows.find(r => r.exportBytes).exportBytes,
    closeMs: at("idle").ms - at("close").ms, idleMs: end.ms - at("idle").ms,
    cacheAtClose: at("idle").cache, cacheEnd: end.cache,
    cellMs: cells.ms, cuts: cells.ffmpeg, probes: cells.ffprobe, cellBytes: cells.bytes,
  };
  const total = (s, role = "") => s.processes.reduce((n, p) => n + (!role || p.role === role ? p.bytes : 0), 0) / mib;
  result.cellPeakMiB = Math.max(...cells.samples.map(s => total(s)));
  result.cellFFmpegPeakMiB = Math.max(...cells.samples.map(s => total(s, "ffmpeg")));
  for (const role of ["", "server", "window", "ffmpeg", "other"]) {
    result[(role || "tree") + "PeakMiB"] = Math.max(...samples.map(s => total(s, role)));
    result[(role || "tree") + "EndMiB"] = total(samples.at(-1), role);
  }
  for (const phase of ["play", "scrub", "export", "idle"]) {
    const list = samples.filter(s => s.phase === phase);
    const first = list[0];
    const last = list.at(-1);
    const previous = new Map<number, number>();
    let cpu = 0;
    for (const s of list) {
      for (const p of s.processes) {
        cpu += p.cpuNs - (previous.get(p.pid) ?? (s === first ? p.cpuNs : 0));
        previous.set(p.pid, p.cpuNs);
      }
    }
    result[phase + "CPU"] = cpu / (last.ms - first.ms) / 10000;
    result[phase + "MiB"] = median(list.map(s => total(s)));
    result[phase + "GPU"] = median(list.map(s => s.gpu));
  }
  const idle = samples.filter(s => s.phase === "idle");
  result.idleStartMiB = total(idle[0]);
  result.idle60MiB = total(idle.find(s => s.ms - at("idle").ms >= 60000) ?? idle.at(-1));
  for (const [index, rest] of marks.filter(r => r.phase === "rest").entries()) {
    const last = rows.filter(r => r.processes && r.phase === "rest" && r.ms >= rest.ms && r.ms < rest.ms + 10000).at(-1);
    result["rest" + index + "MiB"] = total(last);
  }
  return result;
}
for (const variant of ["A", "B"]) {
  const runs = [1, 2, 3, 4, 5].map(n => one(variant + n));
  const medians = Object.fromEntries(Object.keys(runs[0]).map(k => [k, median(runs.map(r => r[k]))]));
  const repeatFailures = runs.filter(r => r.repeatFailed).length;
  console.log(JSON.stringify({ variant, runs, medians, repeatFailures }));
}
