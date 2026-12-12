// In a built app archive on macOS: bun scripts/bench/run.ts <fixture> <new JSONL> [--smoke] [--repeat]
// Run each version in its own archive with the same dist, addon and release window.
// Sampling covers only this server, edit-window and descendants. GPU is machine-wide.
import { appendFileSync, copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync, readdirSync, statSync } from "node:fs";
import { join, resolve } from "node:path";
import { tmpdir } from "node:os";
import { signedInFront } from "../acceptance/front.ts";
import { sample } from "./sample.ts";

const [, , fixture, output] = process.argv;
const smoke = process.argv.includes("--smoke");
const cycles = process.argv.includes("--repeat") ? 4 : 1;
const playMs = smoke ? 3000 : 60000;
const idleMs = smoke ? 3000 : 120000;
writeFileSync(output, "", { flag: "wx", mode: 0o600 });
const home = mkdtempSync(join(tmpdir(), "edit-benchmark-"));
const env = {
  PATH: process.env.PATH, HOME: home, TMPDIR: home, EDIT_KEYCHAIN_FILE: join(home, "keychain.json"),
  EDIT_NO_BROWSER: "1", EDIT_CLAUDE_MAINTENANCE: "0", EDIT_RELAY_URL: "http://127.0.0.1:9",
  EDIT_ACCOUNTS_URL: "http://127.0.0.1:9", EDIT_PREVIEW_TRACE: "1", EDIT_PREVIEW_JS: join(home, "steps.js"),
};
mkdirSync(join(home, "projects"));
copyFileSync(join(fixture, "project.json"), join(home, "projects/benchmark.json"));
writeFileSync(env.EDIT_PREVIEW_JS, "--- wait 1\n" + "const cycles=" + cycles + ", playMs=" + playMs + ", idleMs=" + idleMs + ";\n" + readFileSync(join(import.meta.dir, "player.js"), "utf8"));
const probe = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: () => new Response() });
const port = probe.port!;
await probe.stop(true);
const api = "http://127.0.0.1:" + port;
const roots = new Map<number, string>();
const children: Bun.Subprocess[] = [];
function launch(role: string, command: string[]) {
  const child = Bun.spawn(command, { env, stdin: "pipe", stdout: "ignore", stderr: Bun.file(join(home, role + ".log")) });
  children.push(child);
  roots.set(child.pid, role);
}
function bytes(path: string): number {
  if (!existsSync(path)) return 0;
  return readdirSync(path, { withFileTypes: true }).reduce((sum, entry) => {
    const file = join(path, entry.name);
    return sum + (entry.isDirectory() ? bytes(file) : entry.isFile() ? statSync(file).size : 0);
  }, 0);
}
async function render() {
  const { token } = JSON.parse(readFileSync(join(home, "logs/running.json"), "utf8"));
  const url = api + "/api/projects/benchmark/export";
  const headers = { "content-type": "application/json", "x-edit-token": token };
  const path = join(home, "result.mp4");
  const body = JSON.stringify({ path, keepLocal: true, drive: false, options: { range: [0, smoke ? 30 : 300] } });
  const response = await fetch(url, { method: "POST", headers, body, signal: AbortSignal.timeout(30000) });
  if (!response.ok) throw Error("Export HTTP " + response.status);
  for (let i = 0; i < 1200; ++i) {
    await Bun.sleep(100);
    const result = await fetch(url, { headers, signal: AbortSignal.timeout(5000) });
    const row = (await result.json()).export;
    if (row?.state === "failed" || row?.state === "cancelled") throw Error("Export " + row.state);
    if ((!row || row.state === "done") && existsSync(path) && statSync(path).size > 0) {
      const check = Bun.spawnSync(["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries", "stream=nb_frames", "-of", "csv=p=0", path]);
      const frames = Number(check.stdout.toString().trim());
      log({ exportBytes: statSync(path).size, frames });
      if (frames !== (smoke ? 30 : 300)) throw Error("Unexpected export frame count");
      return;
    }
  }
  throw Error("Export timeout");
}
const start = performance.now();
let phase = "launch";
function log(data: object) {
  appendFileSync(output, JSON.stringify({ ms: performance.now() - start, phase, ...data }) + "\n");
}
let failure: unknown;
function mark(next: string, stats = {}) {
  phase = next;
  console.log(Math.round(performance.now() - start), phase);
  log({ stats, cache: bytes(join(home, "cache")) });
}
const front = signedInFront(api, async request => {
  try {
    const event = await request.json();
    mark(event.phase, event.stats);
    if (phase === "export") await render();
    return new Response("ok");
  } catch (error) {
    failure = error;
    return new Response(null, { status: 500 });
  }
});
let tick = 0;
const timer = setInterval(() => log(sample(roots, tick++ % 4 === 0)), 250);
try {
  launch("server", [process.execPath, resolve("apps/server/src/main.ts"), "serve", "--home", home, "--port", String(port)]);
  while (true) {
    if (performance.now() - start > 30000 || children[0].exitCode != null) throw Error("Server unavailable");
    if (await fetch(api + "/api/health", { signal: AbortSignal.timeout(1000) }).then(r => r.ok, () => false)) break;
    await Bun.sleep(50);
  }
  mark("open");
  launch("window", [resolve("target/release/edit-window"), "--url", "http://127.0.0.1:" + front.port + "/p/benchmark"]);

  while (phase !== "done" && phase !== "failed") {
    if (failure) throw failure;
    if (children.some(c => c.exitCode != null) || performance.now() - start > playMs + idleMs + 240000)
      throw Error("Stopped during " + phase);
    await Bun.sleep(100);
  }
  const trace = readFileSync(join(home, "window.log"), "utf8");
  const draws = [...trace.matchAll(/frame (-?\d+) in ([\d.]+) ms: (?!Ok\()(.*)/g)].map(m => [+m[1], +m[2], m[3].startsWith("Ok")]);
  log({ draws });
  if (phase === "failed") throw Error("Player step failed");
  if (!draws.length) throw Error("No native draws");
} finally {
  clearInterval(timer);
  for (const child of children.reverse()) {
    child.kill();
    await Promise.race([child.exited, Bun.sleep(3000)]);
    if (child.exitCode == null && child.signalCode == null) child.kill("SIGKILL");
    await child.exited;
  }
  await front.stop();
  if (smoke && phase !== "done") console.log("Private smoke logs", home);
  else rmSync(home, { recursive: true, force: true });
}
