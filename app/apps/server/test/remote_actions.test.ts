import { describe, expect, test } from "bun:test";
import * as fs from "node:fs";
import * as os from "node:os";
import { join } from "node:path";

import type { Script } from "@edit/types/writer";

import type { App } from "../src/app.ts";
import * as presence from "../src/presence.ts";
import * as jobs from "../src/jobs.ts";
import { attention, busyWith, disk, IDLE_MS, idleNow, lastUsed, problems, restart, resume, unstick, updateWhenIdle } from "../src/remote_actions.ts";
import * as store from "../src/writer/store.ts";
import { THIS_MACHINE } from "../src/machine.ts";

/** An Edit home with one script in Script mode's folder, and no projects. */
function home(fields: Partial<Script>): [App, string] {
  const root = fs.mkdtempSync(join(os.tmpdir(), "edit-remote-"));
  const id = "4f6c2a1e-0b7d-4c3e-9a5f-2d8e1b6c7a90";
  const script = {
    id, title: "Case", sourceKind: "file", sourceUrl: "", originalPath: "", status: "ready", stage: "", progress: 100, error: null, durationMs: 1_000, revision: 1, createdAt: 0, updatedAt: 0, overview: [], proxyPath: null,
    words: [{ id: "w0", text: "Hi.", startMs: 0, endMs: 500 }], clips: [], ...fields,
  } as Script;
  const dir = store.scriptDir(store.dataDir(root), id);
  fs.mkdirSync(dir, { recursive: true });
  store.write(dir, script);
  return [{ store: { home: root, get: () => null } } as unknown as App, id];
}

describe("remote resume of a script", () => {
  test(`a finished script only on ${THIS_MACHINE} goes to the cloud and isn't imported again`, async () => {
    const [app, id] = home({});
    expect(await resume(app, id)).toBe('"Case": sent to the cloud; its import had finished');
  });

  test("an import waiting on a choice is left for them to answer", async () => {
    const [app, id] = home({ status: "needs_choice", decision: { kind: "no_speech", summary: "No speech was heard.", reason: "no_words" } });
    expect(await resume(app, id)).toContain("its import waits on a choice they make: No speech was heard.");
  });

  test("an id that's neither a project nor a script says so", async () => {
    const [app] = home({});
    await expect(resume(app, "nope")).rejects.toThrow(`There's no project or script nope on ${THIS_MACHINE}.`);
  });
});

describe("remote support's other actions", () => {
  /** A Mac with nothing on it and, with `exporting`, an export running. */
  const quiet = (exporting = false) => {
    const root = fs.mkdtempSync(join(os.tmpdir(), "edit-remote-"));
    return { store: { home: root, get: () => null, list: () => [], cloud: () => null }, scripts: { get: () => null, running: () => false }, agents: { runningProjects: () => [] }, exports: { running: () => exporting } } as unknown as App;
  };

  test("unstick on a Mac with nothing stuck says so; restart refuses while work would be cut off", async () => {
    // A disk with room, whatever the Mac running the tests has (Nov 5: 2.9 GB free here, and unstick cleaned the cache).
    const free = disk.free;
    disk.free = () => 100e9;
    try {
      expect(await unstick(quiet())).toBe("nothing was stuck");
    } finally {
      disk.free = free;
    }
    expect(() => restart(quiet(true))).toThrow("Not restarted: an export would be cut off");
  });

  test("a job given up after restarts needs attention, and unstick starts it again", async () => {
    const app = quiet();
    const home = app.store.home;
    fs.writeFileSync(`${home}/jobs.json`, JSON.stringify([{ key: "export:p1", kind: "export", project: "p1", args: {}, state: "given_up", attempts: 2, started_ms: 0, updated_ms: 0, given_up: "cut short by 3 restarts in a row" }]));
    expect(await attention(app, [], true)).toContain("Job export:p1: not started again (cut short by 3 restarts in a row) (unstick starts it again).");
    const free = disk.free;
    disk.free = () => 100e9;
    try {
      expect(await unstick(app)).toBe("job export:p1: started again");
    } finally {
      disk.free = free;
    }
    expect(jobs.givenUp(home)).toEqual([]);
    expect(await attention(app, [], true)).not.toContain("Job export:p1");
  });

  test("one list of what a restart would cut off, for a remote restart and an update alike; an agent turn only when asked from afar", async () => {
    const app = quiet();
    expect(busyWith(app)).toEqual([]);
    // A footage import (Edit's own) was missed by the remote restart before Nov 1, though an update waited for it.
    Object.assign(app.scripts, { running: () => true });
    expect(busyWith(app)).toEqual(["a footage import"]);
    expect(() => restart(app)).toThrow("Not restarted: a footage import would be cut off");
    Object.assign(app.scripts, { running: () => false });
    Object.assign(app, { agents: { hasRunningTurns: () => true, runningProjects: () => ["p1"] } });
    expect(busyWith(app)).toEqual(["an agent turn"]);
    expect(busyWith(app, false)).toEqual([]);
  });

  test("the problems of the last two days come once per kind, most frequent first, numbers and ids aside", () => {
    const now = Date.parse("2026-10-30T01:00:00");
    const lines = [
      "2026-10-29 23:00:01.000 ERROR [export] p1793273198608-28: export failed after 12 s: decoder stalled at 1200",
      "2026-10-29 23:10:01.000 ERROR [export] p1793132820736-211: export failed after 40 s: decoder stalled at 88",
      "2026-10-29 23:20:01.000 WARN [cloud] reading edit/proxies/a.mp4 in blocks: R2 answered 503 to a block read",
      "2026-10-29 23:20:02.000 INFO [cloud] all fine",
      "2026-10-26 23:20:02.000 ERROR [export] long ago",
    ];
    expect(problems(lines, now)).toEqual([
      "    2× (2 since Edit started) last 2026-10-29 23:10:01 · ERROR [export] p1793132820736-211: export failed after 40 s: decoder stalled at 88",
      "    1× (1 since Edit started) last 2026-10-29 23:20:01 · WARN [cloud] reading edit/proxies/a.mp4 in blocks: R2 answered 503 to a block read",
    ]);
    // Edit started again at 23:15 (Nov 1: a fixed warning's two days read as a live flood): what's still happening comes first.
    expect(problems(lines, now, Date.parse("2026-10-29T23:15:00"))).toEqual([
      "    1× (1 since Edit started) last 2026-10-29 23:20:01 · WARN [cloud] reading edit/proxies/a.mp4 in blocks: R2 answered 503 to a block read",
      "    2× (none since Edit started) last 2026-10-29 23:10:01 · ERROR [export] p1793132820736-211: export failed after 40 s: decoder stalled at 88",
    ]);
  });

  test("diagnostics say when the window was last used, or that it wasn't since Edit started", () => {
    expect(lastUsed(null)).toBe("last used: not since Edit started (no key, click or scroll in its window)");
    expect(lastUsed(1_000, 1_000 + 3 * 60_000)).toMatch(/^last used: 3 min.* ago/);
  });
});

describe("update when idle, and probing an import (Nov 1)", () => {
  const mac = (exporting = false) => {
    const root = fs.mkdtempSync(join(os.tmpdir(), "edit-remote-"));
    return { machine: "Test Mac", store: { home: root, get: () => null, list: () => [], cloud: () => null }, scripts: { get: () => null, running: () => false }, agents: { runningProjects: () => [], hasRunningTurns: () => false }, exports: { running: () => exporting } } as unknown as App;
  };

  test("idle is nobody at the window for 20 minutes and nothing running; the ask is kept until then", () => {
    const now = Date.now();
    presence.used(now - 5 * 60_000);
    expect(idleNow(mac(), now).idle).toBe(false);
    expect(idleNow(mac(), now).why).toContain("5 min ago");
    presence.used(now - IDLE_MS - 1000);
    expect(idleNow(mac(), now)).toEqual({ idle: true, why: "idle" });
    // An export (or an import) carries on after the update: it doesn't keep the Mac from being idle (Nov 10).
    expect(idleNow(mac(true), now)).toEqual({ idle: true, why: "idle" });
    const app = mac();
    expect(updateWhenIdle(app)).toContain("will update once idle");
    expect(fs.existsSync(join(app.store.home, "update-when-idle.json"))).toBe(true);
  });
});

test("each Mac checks itself in its report: a slow line, and work meeting the same failure again and again (honest council, Fable's checks 3 and 4)", async () => {
  const { selfCheck } = await import("../src/remote_actions.ts");
  const speeds = await import("../src/export_speeds.ts");
  const home = fs.mkdtempSync(join(os.tmpdir(), "edit-self-check-"));
  try {
    const app = { store: { home } } as unknown as App;
    speeds.noteDownload(home, 72_000 * 200, 200);
    const key = jobs.begin(home, "script", "s1", { waiting_on: "import" }, "", "importing");
    for (let time = 0; time < 3; time++) jobs.wait(home, key, "something nobody has seen before");
    const said = selfCheck(app);
    expect(said.some((line) => line.startsWith("Footage came down at 0.07 MB/s lately"))).toBe(true);
    expect(said.some((line) => line.startsWith("Job script:s1: the same failure 3 times in a row"))).toBe(true);
    // Running, held, and nothing noted for 20 minutes (Nov 20): said too, held or not; it stops nothing.
    jobs.begin(home, "export", "p1", {}, "", "uploading");
    const rows = JSON.parse(fs.readFileSync(join(home, "jobs.json"), "utf8")) as jobs.Job[];
    rows.find((job) => job.key === "export:p1")!.updated_ms = Date.now() - 20 * 60_000;
    fs.writeFileSync(join(home, "jobs.json"), JSON.stringify(rows));
    expect(selfCheck(app)).toContain("Job export:p1: running, nothing noted for 20 min (step uploading).");
    expect(jobs.get(home, "export:p1")?.state).toBe("running");
  } finally {
    fs.rmSync(home, { recursive: true, force: true });
  }
});
