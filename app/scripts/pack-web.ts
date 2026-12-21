// Nightlies carry the build name and Vite output together, so the exact same native programs can be
// signed with a new UI. Read once at startup by edit-server/src/package.rs. No extraction on disk.
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const [dist, into, build, native] = process.argv.slice(2);
if (!dist || !into || !build || !/^nightly-\d+$/.test(build) || !native) {
  throw new Error("usage: bun scripts/pack-web.ts <dist> <output> <nightly-N> <native build key>");
}

const names = Array.from(new Bun.Glob("**/*").scanSync({ cwd: dist, onlyFiles: true })).sort();
if (!names.includes("index.html")) throw new Error("the UI has no index.html");
const contents = names.map(name => readFileSync(join(dist, name)));
const files = names.map((name, i) => [name, contents[i]!.length]);

// Existing command-line updaters copy only executable files. The tarball sets that bit and this
// first line makes accidental execution fail immediately. In the signed app this is ordinary data.
const header = "#!/usr/bin/false\n" + JSON.stringify({ build, native, files }) + "\n";
writeFileSync(into, Buffer.concat([Buffer.from(header), ...contents]));
