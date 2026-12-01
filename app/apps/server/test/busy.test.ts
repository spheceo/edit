// Nov 8 audit (2b): five answers to "is this busy / who may write" had grown
// apart. They read one module now (busy.ts); these check they agree.

import { expect, test } from "bun:test";

import * as busy from "../src/busy.ts";
import { Entry } from "../src/cloud_projects.ts";
import { busyWith } from "../src/remote_actions.ts";
import * as fs from "node:fs";
import * as os from "node:os";
import { join } from "node:path";

import type { App } from "../src/app.ts";
import { busyHere } from "../src/reviews.ts";

test("what's busy here is one answer: the lock, a restart, Ready for changes and the page all agree", () => {
  const root = fs.mkdtempSync(join(os.tmpdir(), "edit-busy-"));
  const app = { store: { home: root, get: () => null, list: () => [], cloud: () => null }, scripts: { get: () => null, running: () => false }, agents: { runningProjects: () => [] }, exports: { running: () => false } } as unknown as App;
  const cleanup = () => fs.rmSync(root, { recursive: true, force: true });
  try {
    const lockKept = (id: string) => {
      const entry = new Entry({ rev: 1, dirty: false, token: "t" });
      entry.renewedAt = performance.now();
      return entry.step(performance.now(), busy.workingOn(app, id), busy.keepsLock(app, id)) !== "Release";
    };
    // A project nobody here has taken: whether this machine would take its lock now.
    const lockTaken = (id: string) => new Entry({ rev: 1, dirty: false }).step(performance.now(), busy.workingOn(app, id), busy.keepsLock(app, id)) === "Acquire";
    // Nothing running: nothing holds a lock, a restart cuts nothing off, the computer isn't busy.
    expect(busy.workingOn(app, "p1")).toBe(false);
    expect(lockKept("p1")).toBe(false);
    expect(busyWith(app)).toEqual([]);
    expect(busyHere(app)).toBe(false);
    // An agent turn on p1: its lock is kept, a restart would cut it off, the computer is busy; p2 is free.
    Object.assign(app, { agents: { ...app.agents, hasRunningTurns: () => true, runningProjects: () => ["p1"] } });
    expect(busy.workingOn(app, "p1")).toBe(true);
    expect(lockKept("p1")).toBe(true);
    expect(busy.workingOn(app, "p2")).toBe(false);
    expect(busyWith(app)).toEqual(["an agent turn"]);
    expect(busyHere(app)).toBe(true);
    Object.assign(app, { agents: { ...app.agents, hasRunningTurns: () => false, runningProjects: () => [] } });
    // A script import on p2: the same.
    Object.assign(app.scripts, { get: (id: string) => (id === "p2" ? { state: "downloading" } : null), running: () => true });
    expect(busy.workingOn(app, "p2")).toBe(true);
    expect(lockKept("p2")).toBe(true);
    expect(busyWith(app)).toEqual(["a footage import"]);
    // Waiting on the person (a file it couldn't fetch) holds nothing.
    Object.assign(app.scripts, { get: () => ({ state: "waiting" }), running: () => false });
    expect(busy.workingOn(app, "p2")).toBe(false);
    expect(busyWith(app)).toEqual([]);
    // An effect's render or a removal on p3 (Nov 26: two compilations' locks went 15 s after their agents' turns, and
    // their effects were never drawn): a lock held here is kept while it runs, p1's isn't. It never takes one nobody
    // here has (Dec 1, #35: kenobi's leftover renders took SMART Cops while mandalorian exported it).
    const rendering = busy.registerProjectWork((id) => id === "p3");
    expect(busy.workingOn(app, "p3")).toBe(false);
    expect(busy.keepsLock(app, "p3")).toBe(true);
    expect(lockKept("p3")).toBe(true);
    expect(lockKept("p1")).toBe(false);
    expect(lockTaken("p3")).toBe(false);
    expect(lockTaken("p1")).toBe(false);
    rendering();
    expect(lockKept("p3")).toBe(false);
    // Work only its own module knows (a fix) is in the same list.
    const undo = busy.register(() => "a Ready for changes fix");
    expect(busyWith(app)).toEqual(["a Ready for changes fix"]);
    expect(busyHere(app)).toBe(true);
    undo();
    expect(busyHere(app)).toBe(false);
  } finally {
    cleanup();
  }
});

test("what runs now is one list: an effect's render or a removal on any edit keeps the Mac awake and holds a restart; a share waiting for its next try does neither (honest council 7i)", () => {
  const root = fs.mkdtempSync(join(os.tmpdir(), "edit-running-"));
  const app = { store: { home: root, get: () => null, list: () => [{ id: "p1" }, { id: "p2" }], cloud: () => null }, scripts: { get: () => null, running: () => false }, agents: { runningProjects: () => [] }, exports: { running: () => false } } as unknown as App;
  try {
    expect(busy.runningNow(app)).toEqual([]);
    const undo = busy.registerProjectWork((id) => id === "p2");
    expect(busy.runningNow(app)).toEqual(["an effect's render or footage being cleaned"]);
    expect(busyWith(app)).toEqual(busy.runningNow(app));
    undo();
    // A share waiting in the job table isn't running.
    fs.writeFileSync(join(root, "jobs.json"), JSON.stringify([{ key: "share:p1", kind: "share", project: "p1", args: {}, state: "waiting", attempts: 0, started_ms: 1, updated_ms: 1, retry_at: Date.now() + 60_000 }]));
    expect(busy.runningNow(app)).toEqual([]);
    fs.writeFileSync(join(root, "jobs.json"), JSON.stringify([{ key: "share:p1", kind: "share", project: "p1", args: {}, state: "running", attempts: 0, started_ms: 1, updated_ms: 1 }]));
    expect(busy.runningNow(app)).toEqual(["a share"]);
    // A share's full-quality file going up alone (its share done) is running too, by the table's row; a row left
    // running by the run before a restart isn't (its resumer starts it, or nothing does).
    const now = Date.now();
    fs.writeFileSync(join(root, "jobs.json"), JSON.stringify([
      { key: "share:p1", kind: "share", project: "p1", args: {}, state: "done", attempts: 0, started_ms: now, updated_ms: now },
      { key: "full:p1", kind: "full", project: "p1", args: {}, state: "running", attempts: 0, started_ms: now, updated_ms: now },
      { key: "watch:p2", kind: "watch", project: "p2", args: {}, state: "running", attempts: 0, started_ms: 1, updated_ms: 1 },
    ]));
    expect(busy.runningNow(app)).toEqual(["a share's full-quality file"]);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test("a footage import from New project, the chat or the file browser keeps the Mac awake while it runs, and not after (Nov 20)", async () => {
  const importing = await import("../src/import.ts");
  const root = fs.mkdtempSync(join(os.tmpdir(), "edit-running-import-"));
  const app = { store: { home: root, get: () => null, list: () => [], cloud: () => null }, scripts: { get: () => null, running: () => false }, agents: { runningProjects: () => [] }, exports: { running: () => false } } as unknown as App;
  // Held at its folder look (a drive macOS asks about): running all that time.
  const folders = await import("../src/folder_access.ts");
  const { probe, platform } = folders.hooks;
  let answer: () => void = () => {};
  folders.hooks.platform = "darwin";
  folders.hooks.probe = () => new Promise<void>((resolve) => (answer = resolve));
  try {
    const going = importing.importPaths(app, "p1", ["/Volumes/Footage/a.mp4"], false, "").catch(() => undefined);
    await Bun.sleep(20);
    expect(busy.runningNow(app)).toEqual(["a footage import"]);
    answer();
    await going;
    expect(busy.runningNow(app)).toEqual([]);
  } finally {
    Object.assign(folders.hooks, { probe, platform });
    folders.resetForTests();
    fs.rmSync(root, { recursive: true, force: true });
  }
});
