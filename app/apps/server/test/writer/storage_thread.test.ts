// Script mode's storage round (writer/storage.ts) beside the rest of Edit (Dec 2, #26: every ten minutes it read and
// parsed every script.json on the server's thread to order them, room short or not: 3.6 s every ten minutes on Sphe's
// Linux Edit with 160 scripts, 537 MB of JSON, 30 s to 73 s once it swapped; 2.9 to 6.9 s on kenobi). Here 40 scripts
// of ~2 MB each, each with footage the cloud holds, while a timer beats every 20 ms: with room, the round reads none of
// them; short of room, each is read off the thread and a breath taken between, so the longest gap is about a script's
// parse, never all of them.

import { afterAll, expect, test } from "bun:test";
import * as fs from "node:fs";
import * as os from "node:os";
import { join } from "node:path";

import { roundForTests } from "../../src/writer/storage.ts";
import * as store from "../../src/writer/store.ts";

const data = fs.mkdtempSync(join(os.tmpdir(), "edit-storage-thread-"));
afterAll(() => fs.rmSync(data, { recursive: true, force: true }));

const COUNT = 40;
const WORDS = 25_000;
const HOUR = 3_600_000;

function written(index: number): void {
  const id = `7c2f0d3e-4b5e-4f60-8b9c-${String(index).padStart(12, "0")}`;
  const dir = store.scriptDir(data, id);
  fs.mkdirSync(dir, { recursive: true });
  const words = Array.from({ length: WORDS }, (_, at) => ({ text: `word${at}`, start: at * 400, end: at * 400 + 350, speaker: "A", confidence: 0.98 }));
  const at = Date.now() - 2 * HOUR + index;
  const body = { id, title: `Case ${index}`, status: "ready", stage: "ready", revision: 1, updatedAt: at, durationMs: WORDS * 400, originalPath: "", sourceUrl: "", sourceKind: "youtube", words, clips: [], overview: [], progress: 100, error: null, createdAt: 0, proxyPath: null };
  fs.writeFileSync(join(dir, "script.json"), JSON.stringify(body, null, 2));
  fs.writeFileSync(join(dir, "proxy.mp4"), "footage");
  fs.utimesSync(join(dir, "proxy.mp4"), (at - HOUR) / 1000, (at - HOUR) / 1000);
}

/** The longest gap between beats of a 20 ms timer while `work` runs, and how long it took. */
async function gapDuring(work: () => Promise<unknown>): Promise<{ gap: number; took: number }> {
  let last = performance.now();
  let gap = 0;
  const beat = () => {
    const now = performance.now();
    gap = Math.max(gap, now - last);
    last = now;
  };
  const timer = setInterval(beat, 20);
  await Bun.sleep(40);
  last = performance.now();
  gap = 0;
  const started = performance.now();
  await work();
  const took = performance.now() - started;
  beat();
  clearInterval(timer);
  return { gap, took };
}

test("Script mode's storage round reads no script with room, and one at a time without it", async () => {
  for (let index = 0; index < COUNT; index++) written(index);
  // Room enough: nothing is read (only each folder's script.json looked for).
  const roomy = await gapDuring(() => roundForTests(data, new Map(), 0));
  expect(roomy.took).toBeLessThan(250);
  // Short of room: every script is read, but a script at a time (the bar a slow CI Mac still passes, and one read in one go doesn't).
  const short = await gapDuring(() => roundForTests(data, new Map(), Number.POSITIVE_INFINITY));
  expect(short.gap).toBeLessThan(Math.max(250, short.took / 3));
}, 60_000);
