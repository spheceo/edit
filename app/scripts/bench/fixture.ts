// Copy the first 65 seconds of an edit whose originals are fully cached.
// Usage: bun scripts/bench/fixture.ts <home>/projects/<file>.json <new directory>
import { copyFileSync, mkdirSync, readFileSync, realpathSync, writeFileSync, chmodSync } from "node:fs";
import { dirname, extname, join, resolve } from "node:path";

const [, , file, out] = process.argv;
const root = realpathSync(join(dirname(file), "../cache/cloud"));
const p = JSON.parse(readFileSync(file, "utf8"));
const end = Math.round(p.settings.fps * 65);
const clips = p.clips.filter((c) => c.start < end);
for (const c of clips) c.duration = Math.min(c.duration, end - c.start);
mkdirSync(out, { mode: 0o700 });
const media = p.media.filter((m) => clips.some((c) => c.media === m.id));
for (const [i, m] of media.entries()) {
  const source = realpathSync(join(root, m.cloud.original.replace(/^edit\//, "")));
  if (!source.startsWith(root + "/")) throw Error("Original outside cache");
  m.name = "source-" + i + extname(source);
  m.path = resolve(out, m.name);
  copyFileSync(source, m.path);
  chmodSync(m.path, 0o400);
  delete m.cloud;
}
const { version, settings, tracks, next_id } = p;
writeFileSync(join(out, "project.json"), JSON.stringify({ version, people: p.people, id: "benchmark", channel: "benchmark", origin: "dev", name: "Benchmark", settings, tracks, next_id, clips, media }), { mode: 0o400 });
