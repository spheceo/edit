// bun scripts/bench/excerpts.ts <fixture>. Four independent consumers, one cold local cell.
// Count actual subprocess starts, including those too short for the process sampler.
import { mkdtempSync, readFileSync, rmSync, writeFileSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { sample } from "./sample.ts";

const home = mkdtempSync(join(tmpdir(), "edit-cells-"));
try {
  process.env.HOME = home;
  process.env.EDIT_KEYCHAIN_FILE = join(home, "keychain.json");
  process.env.EDIT_RELAY_URL = process.env.EDIT_ACCOUNTS_URL = "http://127.0.0.1:9";
  delete process.env.EDIT_RELAY_TOKEN;
  for (const tool of ["ffmpeg", "ffprobe"]) {
    const file = join(home, tool);
    writeFileSync(file, '#!/bin/sh\necho x >> "$HOME/' + tool + '.calls"\nexec ' + tool + ' "$@"\n', { mode: 0o700 });
    process.env["EDIT_" + tool.toUpperCase()] = file;
  }
  const { prepare } = await import("../../apps/server/src/export_excerpts.ts");
  const project = JSON.parse(readFileSync(join(process.argv[2], "project.json"), "utf8"));
  const source = project.media.find(m => m.kind === "video" && m.duration > 60 && m.path.endsWith(".mp4"));
  project.clips = [{ type: "video", start: 0, duration: 300, media: source.id, source_in: 0 }];
  const urls = new Map([[source.id, source.path]]);
  const originals = new Map([[source.id, "edit/benchmark.mp4"]]);
  const roots = new Map([[process.pid, "worker"]]);
  const samples = [];
  const start = performance.now();
  const timer = setInterval(() => samples.push({ ms: performance.now() - start, ...sample(roots, false) }), 40);
  const rows = await Promise.all(Array.from({ length: 4 }, () => prepare(project, 0, 300, home, urls, originals, undefined, { signal: AbortSignal.timeout(30000) })))
    .finally(() => clearInterval(timer));
  const ms = performance.now() - start;
  if (rows.some(r => r.length !== 1 || r[0].path !== rows[0][0].path)) throw Error("Missing or different cells");
  const count = tool => readFileSync(join(home, tool + ".calls"), "utf8").trim().split("\n").length;
  console.log(JSON.stringify({ ms, ffmpeg: count("ffmpeg"), ffprobe: count("ffprobe"), bytes: statSync(rows[0][0].path).size, samples }));
} finally {
  rmSync(home, { recursive: true, force: true });
}
