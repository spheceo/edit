// A Mac's WebKit helper (webkit_page.ts) seen through a stand-in that speaks its protocol, so it runs anywhere: a share of
// a render's frames ends when no frame comes for its limit, never hangs (#48, Dec 2: a page stalled before its first
// seek, and the render sat still 11 minutes until killed).
import { afterEach, expect, test } from "bun:test";
import fs from "node:fs";
import { join } from "node:path";

import * as webkit from "../src/webkit_page.ts";
import { scratch } from "./helpers/home.ts";

const quiet = webkit.framesHooks.quietMs;
afterEach(() => {
  webkit.framesHooks.quietMs = quiet;
});

/** A stand-in helper: answers `eval` at once; for `frames`, says `frames` frame lines `everyMs` apart, then ok (none: never answers). */
function standIn(dir: string, frames: number | null, everyMs = 0): string {
  const path = join(dir, "edit-webkit");
  fs.writeFileSync(
    path,
    `#!/usr/bin/env bun
const say = (message) => process.stdout.write(JSON.stringify(message) + "\\n");
let rest = "";
for await (const chunk of process.stdin) {
  rest += chunk;
  for (let at = rest.indexOf("\\n"); at >= 0; at = rest.indexOf("\\n")) {
    const command = JSON.parse(rest.slice(0, at));
    rest = rest.slice(at + 1);
    if (command.op === "eval") say({ id: command.id, value: 1 });
    else if (command.op === "frames") {
      const count = ${JSON.stringify(frames)};
      if (count === null) continue;
      for (let n = 0; n < count; n++) {
        await Bun.sleep(${everyMs});
        say({ id: command.id, frame: command.indexes[n] ?? n, bytes: 10 });
      }
      say({ id: command.id, ok: true });
    }
  }
}
`,
  );
  fs.chmodSync(path, 0o755);
  return path;
}

test("a page that never draws a frame of its share is given up on at its limit, its helper closed, said as timed out", async () => {
  const { dir, cleanup } = scratch("webkit-quiet");
  try {
    webkit.framesHooks.quietMs = 300;
    const page = await webkit.open(standIn(dir, null), { profile: "edit-test-", width: 64, height: 36, what: "Rendering an effect" });
    const began = Date.now();
    await expect(page.frames({ indexes: [0, 1, 2], fps: 30, dir, seekMs: 200 }, () => {})).rejects.toThrow(/drew no frame in 1 s \(timed out\)/);
    expect(Date.now() - began).toBeLessThan(3_000);
    expect(page.closed).toBe(true);
  } finally {
    cleanup();
  }
});

test("a page drawing its frames slower than its limit in all, but each within it, goes on to the end", async () => {
  const { dir, cleanup } = scratch("webkit-steady");
  try {
    webkit.framesHooks.quietMs = 200;
    const page = await webkit.open(standIn(dir, 6, 150), { profile: "edit-test-", width: 64, height: 36, what: "Rendering an effect" });
    const landed: number[] = [];
    // 6 frames 150 ms apart: 900 ms in all, past the 300 ms limit, which each frame starts again.
    await page.frames({ indexes: [0, 1, 2, 3, 4, 5], fps: 30, dir, seekMs: 100 }, (index) => landed.push(index));
    expect(landed).toEqual([0, 1, 2, 3, 4, 5]);
    expect(page.closed).toBe(false);
    page.close();
  } finally {
    cleanup();
  }
});
