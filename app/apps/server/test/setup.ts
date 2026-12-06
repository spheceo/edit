// Loaded before every test file (bunfig.toml): a run never uses this Mac's
// own Chrome sign-in to YouTube (youtube_signin.ts); tests that want one turn
// it on against a stand-in Chrome folder.
process.env.EDIT_YOUTUBE_SIGNIN = "0";
// Nor the live relay: a test without its own mock relay (mocks/server.ts useEnv) asks a closed port, so a
// relay check it makes (voices.ts' pyannote flag, Nov 9: the live relay's "on" sent a captions test to Scribe)
// is "unreachable", never production's answer.
process.env.EDIT_RELAY_URL ??= "http://127.0.0.1:9";
// A busy model is asked again after a pause (cast.ts): none in tests.
import { busyTiming } from "../src/cast.ts";
busyTiming.waitMs = 0;
// CI's Macs are virtual: Chrome on their paravirtual graphics card draws a frame 2.5-3.5x slower than on the CPU
// (Nov 16: a screenshot 280-330 ms against 130, a full-size JPEG 276 ms against 76; the effects tests ~4 minutes
// of Check). A team Mac's card is what Edit draws on, so only tests there draw on the CPU.
import { drawing, findShell, webkitHooks } from "../src/chrome_devtools.ts";
if (process.env.CI === "true" && process.platform === "darwin") drawing.gpu = false;
// Effects in WebKit (webkit_page.ts) on a team Mac only: CI's virtual Macs keep Chrome, which their tests were timed on.
if (process.env.CI === "true") webkitHooks.wanted = false;
// Nothing on the NVIDIA card (gpu.ts, #113: a dev server's test run beside production's imports and renders helped wedge
// mandalorian's driver): FFmpeg on the CPU, Chrome on SwiftShader, and Linux's WebKit, which draws on the card
// whatever it's asked, not at all. A test about the card turns it on (`allow`) and goes through the same budget.
import { allow as allowGpu } from "../src/gpu.ts";
allowGpu(false);
if (process.platform === "linux") webkitHooks.wanted = false;
// Edit asks Claude (ai_claude.ts, watch.ts); in tests the mock server's
// stand-in model answers instead (mocks/model.ts).
import { standIn } from "../src/ai_claude.ts";
import { post as standInPost } from "./mocks/model.ts";
standIn.post = standInPost;
// A lesson is checked against what's taught by a model (teaching_conflicts.ts): none in tests unless one says so.
import { hooks as teachingConflictHooks } from "../src/teaching_conflicts.ts";
teachingConflictHooks.ask = async () => ({ conflicts: [] });
// A relay one test left unreachable pauses no later test's background rounds (outages.ts).
import { forgetForTests as forgetOutages } from "../src/outages.ts";
// Every temporary folder a run makes is inside one of its own, removed when the run ends (Nov 13: runs had
// left 7,600 folders, 4.3 GB, in a /tmp that's memory on the Linux machine). One a killed run left goes the
// next time, once three hours old.
import { afterAll, beforeEach } from "bun:test";
import fs from "node:fs";
import os from "node:os";
import { join } from "node:path";
const RUNS = "edit-test-run-";
const shared = os.tmpdir();
for (const name of fs.readdirSync(shared)) {
  if (!name.startsWith(RUNS)) continue;
  try {
    if (Date.now() - fs.statSync(join(shared, name)).mtimeMs > 3 * 3600_000) fs.rmSync(join(shared, name), { recursive: true, force: true });
  } catch {
    // Another run's, going now.
  }
}
const own = fs.mkdtempSync(join(shared, RUNS));
process.env.TMPDIR = own;
// Bun's test runner fires neither "exit" nor "beforeExit" (1.4.0, Nov 18: every run left its folder, 1,522 of them and
// ~10 GB in a day, until /tmp's quota refused every write): a preload's afterAll runs once the last file's tests end.
afterAll(() => fs.rmSync(own, { recursive: true, force: true }));
beforeEach(() => forgetOutages());
process.on("exit", () => fs.rmSync(own, { recursive: true, force: true }));
// Every test sees a roomy disk unless it says otherwise (storage.ts `diskHooks`): what Edit keeps free is a tenth of
// the disk, at least 15 GB (Nov 18), and this machine's /tmp is memory with ~13 GB free, so a test's copies would
// stream here and not on a Mac. A test that measures room sets its own free space, and its disk's size if it matters.
import { diskHooks } from "../src/storage.ts";
diskHooks.free = () => 1e12;
diskHooks.total = () => 100e9;
// And a roomy machine at rest (headroom.ts), never this one's memory, power or idle time: a CI Mac short of memory
// would hold every export back. A test that measures headroom stands its own readers in.
import { hooks as headroomHooks } from "../src/headroom.ts";
headroomHooks.readMemory = async () => ({ pressure: 1, availableBytes: 48 * 1024 ** 3, totalBytes: 64 * 1024 ** 3 });
headroomHooks.output = async () => "";
headroomHooks.platform = "test";
// On a Mac, the headless shell the installed Edit fetched (chrome_devtools.ts), so no test's Chrome is Google Chrome,
// which pops into the Dock and out at every start (Sphe, Nov 30: a server run had the Dock jumping every few
// seconds). Taken up again before each test: chrome_shell.test.ts leaves none behind. CI has none: Google Chrome.
const installedEdit = join(os.homedir(), ".edit");
beforeEach(() => findShell(installedEdit));
// Fonts an effect names and hasn't are fetched from Google Fonts before it's drawn (fonts.ts `fetchNamed`, #107): never
// the real one in a test. A test that wants Google stands its own in (fonts.test.ts), and forgets what it answered.
import { forgetFetchedForTests, net as fontsNet } from "../src/fonts.ts";
fontsNet.fetch = async () => new Response("", { status: 400 });
beforeEach(() => forgetFetchedForTests());
