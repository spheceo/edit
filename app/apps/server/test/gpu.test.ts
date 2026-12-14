// The NVIDIA card shared by every Edit on the machine (gpu.ts, #113): a budget of slots, one `nvidia-smi` at a time
// with a hard end, and the card marked down when it doesn't answer. On a folder of the test's own and a stand-in
// nvidia-smi: never this machine's card or its real folder.
import { afterEach, beforeEach, expect, test } from "bun:test";
import * as fs from "node:fs";
import * as os from "node:os";
import { join } from "node:path";

import * as gpu from "../src/gpu.ts";

const saved = { ...gpu.hooks };
const probeMs = gpu.timing.probeMs;
// A freshly written shell fixture can take 300 ms to start on macOS. Leave
// time for its first instruction, still well below the 5 s bound on a hung probe.
const fixtureProbeMs = process.platform === "darwin" ? 1_000 : 200;
let dir = "";
const children: ReturnType<typeof Bun.spawn>[] = [];

beforeEach(() => {
  dir = fs.mkdtempSync(join(os.tmpdir(), "gpu-"));
  Object.assign(gpu.hooks, { dir, platform: "linux", nvidia: () => true, allowed: true, nvenc: true, learn: null, tellEngine: null, cap: () => gpu.CAP, bootId: () => "this-boot" });
  gpu.resetForTests();
  gpu.hooks.nvenc = true;
  // Asking the engine again whether NVENC answers (native/index.ts), as the card comes back.
  gpu.hooks.learn = () => {
    gpu.hooks.nvenc = true;
  };
});

afterEach(() => {
  for (const child of children.splice(0)) child.kill("SIGKILL");
  Object.assign(gpu.hooks, saved);
  gpu.timing.probeMs = probeMs;
  gpu.resetForTests();
  fs.rmSync(dir, { recursive: true, force: true });
});

/** A stand-in nvidia-smi: each run noted in `runs`, then `body`. */
function smi(body: string): { runs: () => number } {
  const runs = join(dir, "runs");
  const program = join(dir, "nvidia-smi");
  fs.writeFileSync(program, `#!/bin/sh\necho x >> '${runs}'\n${body}\n`, { mode: 0o755 });
  gpu.hooks.smi = () => program;
  return { runs: () => (fs.existsSync(runs) ? fs.readFileSync(runs, "utf8").split("\n").filter(Boolean).length : 0) };
}

test("the machine's budget gives CAP slots, then none; one given back is free again, and a gone process's is cleared", () => {
  const slots = Array.from({ length: gpu.CAP }, (_, n) => gpu.video(`proxy ${n}`));
  expect(slots.every((slot) => slot?.nvidia === true)).toBe(true);
  expect(gpu.video("one more")).toBeNull();
  expect(gpu.card("a Chrome")).toBeNull();
  // An export already on the card is counted beyond it.
  const export_ = gpu.hold("an export");
  expect(export_).not.toBeNull();
  expect(gpu.held().map((one) => one.label)).toContain("an export");
  export_!.release();
  slots[0]!.release();
  slots[0]!.release();
  const again = gpu.video("again");
  expect(again).not.toBeNull();
  // Another Edit's slot whose process is gone: removed as the budget's looked at.
  again!.release();
  slots[1]!.release();
  fs.writeFileSync(join(dir, "slots", `0000000000001-999999999-t1`), "a crashed Edit's proxy");
  expect(gpu.held().some((one) => one.label === "a crashed Edit's proxy")).toBe(false);
  expect(gpu.video("after")).not.toBeNull();
});

test("given back as what used it ends", async () => {
  const slot = gpu.video("a cut")!;
  let end!: () => void;
  slot.until(new Promise<void>((resolve) => (end = resolve)));
  expect(gpu.held()).toHaveLength(1);
  end();
  await Bun.sleep(0);
  expect(gpu.held()).toHaveLength(0);
});

test("tests, a Mac and a card without NVENC: nothing counted, and nothing on NVIDIA's card unless allowed", () => {
  gpu.hooks.allowed = false;
  expect(gpu.video("x")).toBeNull();
  expect(gpu.card("x")).toBeNull();
  gpu.hooks.allowed = true;
  gpu.hooks.nvenc = false;
  expect(gpu.video("x")).toBeNull();
  // Chrome on the card needs no NVENC.
  expect(gpu.card("x")?.nvidia).toBe(true);
  gpu.hooks.platform = "darwin";
  gpu.hooks.nvidia = () => false;
  expect(gpu.video("x")?.nvidia).toBe(false);
  expect(gpu.card("x")?.nvidia).toBe(false);
});

test("an nvidia-smi that doesn't answer in time marks the card down; new work goes to the CPU; an answer marks it up", async () => {
  gpu.timing.probeMs = fixtureProbeMs;
  const hung = smi("exec sleep 30");
  const changes: (gpu.Down | null)[] = [];
  const stop = gpu.onChange((now) => changes.push(now));
  try {
    const began = Date.now();
    expect(await gpu.ask(["--query-gpu=utilization.gpu"])).toBeNull();
    expect(Date.now() - began).toBeLessThan(5_000);
    expect(hung.runs()).toBe(1);
    expect(gpu.isDown()).not.toBeNull();
    expect(gpu.downWords()).toMatch(/^GPU not responding since \d\d:\d\d — restart the computer$/);
    expect(gpu.video("a proxy")).toBeNull();
    expect(gpu.card("a Chrome")).toBeNull();
    expect(gpu.hold("an export")).toBeNull();
    // Every Edit on the machine reads it (its file), not just the one that asked.
    expect(JSON.parse(fs.readFileSync(join(dir, "down.json"), "utf8"))).toMatchObject({ boot: "this-boot" });
    // The killed one has ended: asked again, it answers, and the card is up.
    await Bun.sleep(300);
    smi("echo 37");
    expect(await gpu.ask(["--query-gpu=utilization.gpu"])).toBe("37\n");
    expect(gpu.isDown()).toBeNull();
    expect(gpu.video("a proxy")).not.toBeNull();
    expect(changes.map((one) => one === null)).toEqual([false, true]);
  } finally {
    stop();
  }
});

test("one nvidia-smi on the machine at a time: one still running past its end marks the card down, and none is started beside it", async () => {
  gpu.timing.probeMs = fixtureProbeMs;
  const asked = smi("echo 37");
  // Another Edit's, stuck (a process in the driver never ends): its pid alive, started before the probe deadline.
  const stuck = Bun.spawn(["sleep", "30"]);
  children.push(stuck);
  const since = Date.now() - fixtureProbeMs - 1_000;
  fs.writeFileSync(join(dir, "probe"), `${stuck.pid} ${since}`);
  expect(await gpu.ask(["--query-gpu=utilization.gpu"])).toBeNull();
  expect(await gpu.ask(["--query-gpu=utilization.gpu"])).toBeNull();
  expect(asked.runs()).toBe(0);
  expect(gpu.isDown()?.since).toBe(since);
  // Once it's gone, the next ask runs and answers.
  stuck.kill("SIGKILL");
  await stuck.exited;
  expect(await gpu.ask(["--query-gpu=utilization.gpu"])).toBe("37\n");
  expect(asked.runs()).toBe(1);
  expect(gpu.isDown()).toBeNull();
});

test("asked twice at once in one Edit: one nvidia-smi", async () => {
  const asked = smi("sleep 0.2; echo 12");
  const [a, b] = await Promise.all([gpu.ask(["-q"]), gpu.ask(["-q"])]);
  expect([a, b]).toEqual(["12\n", "12\n"]);
  expect(asked.runs()).toBe(1);
});

test("asked at once by several Edits on the machine: one nvidia-smi, and its claim held until it ends", async () => {
  // Each run notes whether another was running beside it.
  const running = join(dir, "running");
  const overlaps = join(dir, "overlaps");
  const asked = smi(`[ -e '${running}' ] && echo x >> '${overlaps}'; touch '${running}'; sleep 0.5; rm '${running}'; echo 9`);
  const script = join(dir, "ask.ts");
  fs.writeFileSync(
    script,
    `import * as gpu from ${JSON.stringify(join(import.meta.dir, "../src/gpu.ts"))};
Object.assign(gpu.hooks, { dir: ${JSON.stringify(dir)}, platform: "linux", nvidia: () => true, smi: () => ${JSON.stringify(join(dir, "nvidia-smi"))}, bootId: () => "this-boot" });
await Bun.sleep(Number(process.argv[2]) - Date.now());
console.log(JSON.stringify(await gpu.ask(["-q"])));
process.exit(0);
`,
  );
  const at = Date.now() + 1_500;
  const edits = Array.from({ length: 6 }, () => Bun.spawn([process.execPath, script, String(at)], { stdout: "pipe", stderr: "inherit" }));
  children.push(...edits);
  const answers = await Promise.all(edits.map(async (edit) => (await new Response(edit.stdout).text()).trim()));
  // Never two at once (an Edit that starts late, after one ended, may ask again): each answer is its own run.
  expect(fs.existsSync(overlaps)).toBe(false);
  const answered = answers.filter((one) => one === JSON.stringify("9\n")).length;
  expect(answered).toBeGreaterThanOrEqual(1);
  expect(answered + answers.filter((one) => one === "null").length).toBe(6);
  expect(asked.runs()).toBe(answered);
  // Its file went with it: the next ask runs.
  expect(fs.existsSync(join(dir, "probe"))).toBe(false);
  expect(await gpu.ask(["-q"])).toBe("9\n");
  expect(asked.runs()).toBe(answered + 1);
});

test("an nvidia-smi that says the driver can't be reached marks it down with its words", async () => {
  smi("echo 'Failed to initialize NVML: Driver/library version mismatch' >&2; exit 18");
  expect(await gpu.ask(["-q"])).toBeNull();
  expect(JSON.parse(fs.readFileSync(join(dir, "down.json"), "utf8")).why).toBe("Failed to initialize NVML: Driver/library version mismatch");
});

test("marked down before the computer last restarted: that restart was the fix", () => {
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(join(dir, "down.json"), JSON.stringify({ since: Date.now() - 3_600_000, why: "hung", boot: "an-earlier-boot" }));
  expect(gpu.isDown()).toBeNull();
  expect(gpu.video("a proxy")).not.toBeNull();
});

test("the time is the clock's today, with the date on another day", () => {
  const today = new Date(2026, 11, 6, 15, 0).getTime();
  expect(gpu.clock(new Date(2026, 11, 6, 14, 41).getTime(), today)).toBe("14:41");
  expect(gpu.clock(new Date(2026, 11, 5, 9, 5).getTime(), today)).toBe("Dec 5 09:05");
});
