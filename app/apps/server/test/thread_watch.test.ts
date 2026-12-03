import { expect, test } from "bun:test";
import * as fs from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import * as diag from "../src/diag.ts";
import * as threadWatch from "../src/thread_watch.ts";

/** The thread kept for `ms` by work that allocates as it goes (so JSC's collector has its share too). */
function keep(ms: number): void {
  const until = performance.now() + ms;
  let kept: number[][] = [];
  while (performance.now() < until) {
    kept.push(new Array(64).fill(kept.length));
    if (kept.length > 50_000) kept = [];
  }
}

test("a hold of the thread is said from beside it while it lasts, again while it goes on, and as it ends", async () => {
  const started = Date.now();
  const dir = fs.mkdtempSync(join(tmpdir(), "edit-thread-watch-"));
  const logPath = join(dir, "edit.log");
  threadWatch.stopForTests();
  const stop = threadWatch.watch({ logPath, stalledMs: 1_000, againMs: 700, checkMs: 100, beatMs: 100 });
  try {
    // The Worker starts and looks a few times with the beat on time: nothing said.
    await Bun.sleep(500);
    expect(fs.existsSync(logPath) ? fs.readFileSync(logPath, "utf8") : "").toBe("");
    keep(2_000);
    // The thread's back: the next beat, then the Worker's next look.
    await Bun.sleep(600);
    const lines = fs.readFileSync(logPath, "utf8").trim().split("\n");
    const stalled = lines.filter((line) => line.includes("WARN [thread] stalled "));
    expect(stalled.length).toBe(2);
    expect(stalled[0]).toMatch(/stalled 1\.\d s: nothing in Edit has run since \d\d:\d\d:\d\d; resident [\d.]+ [MG]B/);
    expect(stalled[0]).toContain("JavaScript heap");
    expect(stalled[1]).toMatch(/stalled 1\.\d s: still nothing in Edit has run/);
    if (process.platform === "linux") {
      // Each thread by name, the server's own as `main`, busy for nearly all of it.
      const main = /processor over the last [\d.]+ m?s: .*main (\d+)%/.exec(stalled[0] ?? "");
      expect(Number(main?.[1])).toBeGreaterThan(70);
      expect(stalled[0]).toMatch(/\(all \d+ threads \d+%\)/);
    }
    const back = lines.filter((line) => line.includes("INFO [thread] the server's thread is back after "));
    expect(back.length).toBe(1);
    expect(back[0]).toMatch(/back after 2\.[0-2] s stalled; resident/);
    // Kept for the report too, once the thread had its turn.
    await Bun.sleep(50);
    // Only the watchdog's own lines: other files in the same process log holds under "thread" too.
    const watchdog = (line: diag.Line) => line.area === "thread" && /^stalled |^the server.s thread is back after /.test(line.message);
    expect(diag.lines(2000).filter((line) => line.at >= started && watchdog(line)).length).toBe(3);
  } finally {
    stop();
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
