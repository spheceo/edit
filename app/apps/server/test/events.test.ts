// events.ts, waits.ts and cli_wait.ts (#38): the one stream, the server's waits (a stall or a failure ends one at
// once), and `edit wait`'s exit codes through a server that fails the work, stops, or comes back.

import { afterAll, afterEach, beforeAll, beforeEach, expect, spyOn, test } from "bun:test";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";

import type { App } from "../src/app.ts";
import { target } from "../src/cli_client.ts";
import { changed, steadyWords } from "../src/cli_events.ts";
import { duration, EXIT, firstNonzero, jobKeyOf, joined, keyQuery, out, thenEnv, timing as waitTiming, waitOn } from "../src/cli_wait.ts";
import * as effects from "../src/effects.ts";
import * as events from "../src/events.ts";
import { backendFor } from "../src/farm/routes.ts";
import { Router } from "../src/http/router.ts";
import * as jobs from "../src/jobs.ts";
import * as waits from "../src/waits.ts";

let home: string;
const savedBackend = backendFor.make;

beforeEach(() => {
  home = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "edit-events-")));
  events.resetForTests();
  waits.resetForTests();
  // Never Convex: the farm's tasks are the test's.
  backendFor.make = () => ({
    query: () => Promise.reject(new Error("no farm in tests")),
    mutation: () => Promise.reject(new Error("no farm in tests")),
    watch: (_name, _args, _onValue, onError) => {
      onError(new Error("no farm in tests"));
      return () => {};
    },
  });
});

afterEach(() => {
  backendFor.make = savedBackend;
  waits.resetForTests();
  fs.rmSync(home, { recursive: true, force: true });
});

type Row = { id: string; state: string; progress: number; path: string; updated_ms: number; error?: string };

/** An app with only what the waits read. */
function appWith(rows: Row[] = []): App {
  return {
    store: { home, get: (id: string) => (id === "p1" ? { project: { name: "Boyfriends" } } : null), subscribe: () => () => {} },
    exports: { activity: () => rows },
    agents: {},
  } as unknown as App;
}


test("edit wait renders: one project or every project, and several projects share one wait call's shape (#184)", () => {
  expect(() => waits.specOf({ what: "renders" })).not.toThrow();
  expect(waits.WHATS).toContain("renders");
  expect(firstNonzero([{ code: 0 }, { code: 2 }, { code: 1 }])).toBe(2);
  expect(firstNonzero([{ code: 0 }, { code: 0 }])).toBe(0);
  expect(steadyWords("working · 4 min so far · last: looking")).toBe(steadyWords("working · 7 min so far · last: looking"));
  const seen = new Map<string, string>();
  const base = { seq: 1, at: 1, severity: "info" as const, kind: "task" as const, project: null, text: "export r7 working · 4 min so far", data: { task: "t1", progress: 0.4 } };
  expect(changed(base, seen)).toBe(true);
  expect(changed({ ...base, text: "export r7 working · 5 min so far" }, seen)).toBe(false);
  expect(changed({ ...base, data: { task: "t1", progress: 0.5 } }, seen)).toBe(true);
});

test("edit wait renders scans only projects with renders in flight or changed lately, once each (#184)", async () => {
  const now = Date.now();
  const states: Record<string, { name: string; fresh: boolean; state: string | null }[]> = {
    p1: [{ name: "court", fresh: false, state: null }],
    p2: [{ name: "map", fresh: true, state: null }],
    p3: [{ name: "never", fresh: false, state: null }],
  };
  const scanned: string[] = [];
  const active = spyOn(effects, "renderingProjects").mockReturnValue(["p1"]);
  const read = spyOn(effects, "renderStates").mockImplementation((_app: App, project: string) => {
    scanned.push(project);
    return states[project] ?? [];
  });
  const start = spyOn(effects, "ensureRendering").mockImplementation(() => {});
  try {
    const app = {
      store: {
        home,
        visible: () => [
          { id: "p1", name: "Stale", modified_ms: 0 },
          { id: "p2", name: "Fresh", modified_ms: now },
          { id: "p3", name: "Old", modified_ms: 0 },
        ],
      },
    } as unknown as App;
    const pending = await waits.check(app, { what: "renders", since: now });
    expect(pending.state).toBe("pending");
    expect(pending.data).toMatchObject({ projects: 1, effects: 1 });
    expect(pending.line).toContain("Stale:");
    expect(scanned).toEqual(["p1", "p2"]);
    expect(scanned.filter((one) => one === "p1")).toHaveLength(1);
    states.p1 = [{ name: "court", fresh: true, state: null }];
    scanned.length = 0;
    expect(await waits.check(app, { what: "renders", since: now })).toMatchObject({ state: "done", line: "every project's effects are rendered" });
    expect(scanned).toEqual(["p1", "p2"]);
    expect(scanned).not.toContain("p3");
  } finally {
    active.mockRestore();
    read.mockRestore();
    start.mockRestore();
  }
});

test("the bus keeps what's said for a late client, by project, with the project's name and one line each", () => {
  events.naming.name = (id) => (id === "p1" ? "71-Year-Old Grandma Arrested at Walmart" : null);
  const heard: events.EditEvent[] = [];
  const stop = events.subscribe((event) => heard.push(event));
  events.publish("export", "exporting", { project: "p1" });
  events.publish("machine", "memory low: 0.9 GB free of 8 GB", { severity: "warn" });
  events.publish("export", "exporting", { project: "p2" });
  stop();
  events.publish("server", "stopping", { severity: "warn" });
  expect(heard.map((one) => one.kind)).toEqual(["export", "machine", "export"]);
  expect(heard[0]!.project).toEqual({ id: "p1", name: "71-Year-Old Grandma Arrested at Walmart" });
  expect(heard[0]!.seq).toBeLessThan(heard[1]!.seq);
  // A client asking about p1 hears p1's and the machine's own, never p2's.
  expect(events.recent(0, "p1").map((one) => one.text)).toEqual(["exporting", "memory low: 0.9 GB free of 8 GB", "stopping"]);
  expect(events.recent(Date.now() + 1)).toEqual([]);
  const line = events.line(heard[1]!);
  expect(line).toMatch(/^\d\d:\d\d:\d\d WARN  machine\s+memory low/u);
  expect(events.line(heard[0]!)).toContain("71-Year-Old Grandma Arreste… exporting");
});

test("progress is said by tenths, not every tick; a job's stop is said with why, only for the kinds people wait on", () => {
  for (let at = 0; at <= 100; at += 1) events.progress("full", "full:p1:key", "p1", at / 100, `${at}%`);
  expect(events.recent(0).map((one) => one.text)).toEqual(["0%", "10%", "20%", "30%", "40%", "50%", "60%", "70%", "80%", "90%", "100%"]);
  events.resetForTests();
  events.job("export:p1", "waiting", "disk full: needs 7.4 GB, 6.6 GB free", Date.now() + 300_000);
  events.job("smooth:p1:clip", "failed", "whatever");
  events.job("share:p1", "failed", "the relay refused");
  const said = events.recent(0);
  expect(said.map((one) => [one.kind, one.severity])).toEqual([
    ["export", "warn"],
    ["review", "error"],
  ]);
  expect(said[0]!.text).toMatch(/^the export is waiting: disk full: needs 7.4 GB, 6.6 GB free; tried again by itself at \d\d:\d\d:\d\d$/u);
});

test("the job table says its waits and failures on the stream as they happen", () => {
  const key = jobs.begin(home, "export", "p1", {});
  jobs.wait(home, key, new Error("ENOSPC: no space left on device"));
  jobs.settle(home, key, "failed", { error: "Edit's own bug" });
  const said = events.recent(0).map((one) => `${one.severity} ${one.text}`);
  expect(said[0]).toStartWith("warn the export is waiting: ENOSPC");
  expect(said[1]).toBe("error the export failed: Edit's own bug");
});

test("a wait ends as failed at once when its work stalls waiting on something it can't get, or fails", async () => {
  const app = appWith([{ id: "p1", state: "running", progress: 0.85, path: "/x.mp4", updated_ms: Date.now() }]);
  waits.farmForTests([]);
  const since = Date.now();
  expect((await waits.check(app, { what: "export", project: "p1", since })).state).toBe("pending");
  const key = jobs.begin(home, "export", "p1", {});
  jobs.wait(home, key, new Error("ENOSPC: no space left on device"));
  const stalled = await waits.check(app, { what: "export", project: "p1", since });
  expect(stalled.state).toBe("failed");
  expect(stalled.line).toStartWith("the export is waiting: ENOSPC");
  jobs.end(home, key);
  const done = appWith([{ id: "p1", state: "done", progress: 1, path: "/Movies/Edit/Boyfriends.mp4", updated_ms: Date.now() }]);
  expect(await waits.check(done, { what: "export", project: "p1", since })).toEqual({ state: "done", line: "/Movies/Edit/Boyfriends.mp4", data: { path: "/Movies/Edit/Boyfriends.mp4" } });
  // Nothing there, the farm heard: nothing to wait on (exit 2), not a wait for ever.
  expect((await waits.check(appWith(), { what: "export", project: "p1", since })).state).toBe("none");
});

test("edit wait export: a failed export from before the wait isn't this one's, and doesn't end it", async () => {
  waits.farmForTests([]);
  const key = jobs.begin(home, "export", "p1", {});
  jobs.settle(home, key, "failed", { error: "yesterday's disk was full" });
  // The wait began well after that failure (by more than the ten minutes a just-ended export counts for).
  const later = Date.now() + 11 * 60_000;
  expect(await waits.check(appWith(), { what: "export", project: "p1", since: later })).toMatchObject({ state: "none" });
  // One that failed as the wait began is still its outcome.
  expect(await waits.check(appWith(), { what: "export", project: "p1", since: Date.now() })).toMatchObject({ state: "failed", line: "the export failed: yesterday's disk was full" });
});

test("edit wait clean and edit wait <job key>: a removal, and any row edit jobs lists, to its end (#98)", async () => {
  const app = appWith();
  const since = Date.now();
  expect(await waits.check(app, { what: "clean", project: "p1", since })).toMatchObject({ state: "none" });
  const key = jobs.begin(home, "clean", "p1", { fraction: 0.4, chunks_done: 4, chunks_total: 10 }, "", "cleaning");
  expect(await waits.check(app, { what: "clean", project: "p1", since })).toMatchObject({ state: "pending", line: "removing: cleaning 40%, 4 of 10 chunks", data: { job: key, progress: 0.4 } });
  jobs.settle(home, key, "failed", { error: "the GPU went away" });
  expect(await waits.check(app, { what: "clean", project: "p1", since })).toMatchObject({ state: "failed", line: "the removal failed: the GPU went away" });
  // Ended well with nothing kept to show (its row crossed off): done, not "nothing to wait on".
  jobs.begin(home, "clean", "p1", {}, "", "cleaning");
  jobs.end(home, key);
  expect(await waits.check(app, { what: "clean", project: "p1", since })).toEqual({ state: "done", line: "the removal is done" });
  // A row of any other kind, by its key: under way, then crossed off; cancelled from edit jobs is said as such.
  const footage = jobs.begin(home, "footage", "p1", {}, "drive", "downloading “Raid”");
  expect(await waits.check(app, { what: "job", job: footage, since })).toMatchObject({ state: "pending", line: `${footage}: downloading “Raid”` });
  jobs.end(home, footage);
  expect(await waits.check(app, { what: "job", job: footage, since })).toMatchObject({ state: "done" });
  jobs.begin(home, "footage", "p1", {}, "drive");
  jobs.cancelled(footage);
  jobs.end(home, footage);
  expect(await waits.check(app, { what: "job", job: footage, since })).toEqual({ state: "failed", line: `${footage} was cancelled` });
  expect(await waits.check(app, { what: "job", job: "footage:p9", since })).toMatchObject({ state: "none", line: "no job footage:p9 (edit jobs lists them)" });
  expect(() => waits.specOf({ what: "job" })).toThrow("Name the job");
});

test("edit wait <key>: a key edit jobs lists goes to its own wait, a prefix of one too (#98)", () => {
  expect(keyQuery("export:p1-2")).toEqual({ what: "export", project: "p1-2" });
  expect(keyQuery("share:p1-2")).toEqual({ what: "review", project: "p1-2" });
  expect(keyQuery("full:p1-2:3")).toEqual({ what: "full", project: "p1-2" });
  expect(keyQuery("clean:p1-2")).toEqual({ what: "clean", project: "p1-2" });
  expect(keyQuery("effect:p1-2:Lower Third")).toEqual({ what: "render", project: "p1-2", effect: "Lower Third" });
  expect(keyQuery("footage:p1-2:drive")).toEqual({ what: "job", job: "footage:p1-2:drive" });
  const keys = ["export:p1-2", "share:p1-2", "share:p1-3"];
  expect(jobKeyOf("export", keys)).toBe("export:p1-2");
  expect(jobKeyOf("share:p1-3", keys)).toBe("share:p1-3");
  expect(jobKeyOf("r7gms", keys)).toBeNull();
  expect(() => jobKeyOf("share", keys)).toThrow('"share" matches share:p1-2, share:p1-3');
});

test("edit wait agent: waits while the farm hasn't answered, and a turn from before the wait isn't the one waited on", async () => {
  const since = Date.now();
  let entries: { kind: string; at?: number; text?: string }[] = [
    { kind: "user", at: since - 3 * 3600_000, text: "Tighten the intro" },
    { kind: "assistant", at: since - 3 * 3600_000, text: "Tightened." },
  ];
  const app = { ...appWith(), agents: { turn: () => ({ running: false, entries }) } } as unknown as App;
  // `edit do` just sent its task; the farm hasn't answered yet.
  waits.farmForTests(null);
  expect(await waits.check(app, { what: "agent", project: "p1", since })).toEqual({ state: "pending", line: "looking at the farm's tasks" });
  // Heard, its task placed: it waits on that.
  const task = { taskId: "t1", shortId: "ag12c", kind: "agent", projectId: "p1", projectName: "Boyfriends", what: "Now the outro", state: "placed", machine: "kenobi", progress: 0, step: null, why: null, error: null, attempts: 0, createdAt: since, startedAt: null, endedAt: null };
  waits.farmForTests([task]);
  expect((await waits.check(app, { what: "agent", project: "p1", since })).state).toBe("pending");
  // No task and only a turn from hours ago: nothing to wait on, never done.
  waits.farmForTests([]);
  expect((await waits.check(app, { what: "agent", project: "p1", since })).state).toBe("none");
  // A turn that ended just now is the one waited on.
  entries = [
    { kind: "user", at: since - 30_000, text: "Now the outro" },
    { kind: "assistant", at: since - 1_000, text: "Outro tightened." },
  ];
  expect(await waits.check(app, { what: "agent", project: "p1", since })).toMatchObject({ state: "done", line: "the agent's turn ended: Outro tightened." });
});

test("a farm task is followed to its end, and its changes are said on the stream (a retry, a failure)", async () => {
  const app = appWith();
  const task = { taskId: "t1", shortId: "ab12c", kind: "review", projectId: "p1", projectName: "Boyfriends", what: "review link", state: "running", machine: "kenobi", progress: 0.5, step: "exporting", why: null, error: null, attempts: 0, createdAt: Date.now(), startedAt: Date.now() - 60_000, endedAt: null };
  waits.farmForTests([task]);
  const running = await waits.check(app, { what: "task", task: "ab12c", since: Date.now() });
  expect(running.state).toBe("pending");
  expect(running.line).toContain("review ab12c on kenobi: 50% exporting · about 1 min left");
  // The review's full-quality file isn't up while its review task runs.
  expect((await waits.check(app, { what: "full", project: "p1", since: Date.now() })).line).toStartWith("the review isn't up yet");
  waits.farmForTests([{ ...task, attempts: 1 }]);
  waits.farmForTests([{ ...task, attempts: 1, state: "failed", error: "the share failed: disk full", endedAt: Date.now() }]);
  expect(events.recent(0).map((one) => `${one.severity} ${one.text}`)).toEqual(["warn review ab12c tried again (try 2)", "error review ab12c failed: the share failed: disk full"]);
  const failed = await waits.check(app, { what: "review", project: "p1", since: Date.now() });
  expect(failed).toMatchObject({ state: "failed", line: "review ab12c failed: the share failed: disk full" });
  waits.farmForTests([{ ...task, state: "done", progress: 1, endedAt: Date.now(), result: JSON.stringify({ url: "https://feedback.example/r/abc", version: 3 }) }]);
  expect(await waits.check(app, { what: "review", project: "p1", since: Date.now() })).toMatchObject({ state: "done", line: "https://feedback.example/r/abc v3", data: { url: "https://feedback.example/r/abc", version: 3 } });
});

test("/api/wait streams the state as it changes, the warnings on its project at once, then one end line", async () => {
  waits.timing.lookMs = 20;
  const rows = [{ id: "p1", state: "running", progress: 0.4, path: "/x.mp4", updated_ms: Date.now() }];
  const app = appWith(rows);
  waits.farmForTests([]);
  const router = new Router<App>();
  waits.routes(router);
  const found = router.match("GET", "/api/wait");
  if (found.kind !== "route") throw new Error("no /api/wait");
  const url = new URL(`http://127.0.0.1/api/wait?what=export&project=p1&since=${Date.now()}`);
  const response = (await found.route.handler({ app, request: new Request(url.toString()), url, route: "/api/wait", params: {}, query: url.searchParams, bodyLimit: null, upgrade: () => false }))!;
  const reader = response.body!.getReader();
  const lines: Record<string, unknown>[] = [];
  let left = "";
  const next = async () => {
    while (!left.includes("\n")) {
      const { value, done } = await reader.read();
      if (done) return null;
      left += new TextDecoder().decode(value);
    }
    const at = left.indexOf("\n");
    const one = JSON.parse(left.slice(0, at)) as Record<string, unknown>;
    left = left.slice(at + 1);
    lines.push(one);
    return one;
  };
  expect((await next())!.hello).toMatchObject({ pid: process.pid });
  expect((await next())!.status).toMatchObject({ state: "pending", line: "exporting 40%" });
  events.publish("machine", "memory tight: 0.4 GB free", { severity: "warn" });
  expect(((await next())!.event as events.EditEvent).text).toBe("memory tight: 0.4 GB free");
  rows[0] = { id: "p1", state: "done", progress: 1, path: "/Movies/Edit/Boyfriends.mp4", updated_ms: Date.now() };
  for (;;) {
    const one = await next();
    if (one === null) throw new Error("ended without an end line");
    if (one.end !== undefined) {
      expect(one.end).toMatchObject({ state: "done", line: "/Movies/Edit/Boyfriends.mp4" });
      break;
    }
  }
  expect(await reader.read()).toMatchObject({ done: true });
  waits.timing.lookMs = 3_000;
});

test("a watch held by the server ends with an event once its work is done, and is let go", async () => {
  const rows: Row[] = [{ id: "p1", state: "running", progress: 0.4, path: "/x.mp4", updated_ms: Date.now() }];
  const app = appWith(rows);
  waits.farmForTests([]);
  const router = new Router<App>();
  waits.routes(router);
  const add = router.match("POST", "/api/watches");
  if (add.kind !== "route") throw new Error("no /api/watches");
  const url = new URL("http://127.0.0.1/api/watches");
  const request = new Request(url.toString(), { method: "POST", body: JSON.stringify({ what: "export", project: "p1", since: Date.now(), notify: false }), headers: { "content-type": "application/json" } });
  const made = (await (await add.route.handler({ app, request, url, route: "/api/watches", params: {}, query: url.searchParams, bodyLimit: null, peerAddress: "127.0.0.1", upgrade: () => false }))!.json()) as { id: string; title: string };
  expect(made.title).toBe("export of Boyfriends");
  // The look the route started of its own.
  await Bun.sleep(30);
  await waits.lookAtWatches(app);
  expect(waits.readWatches(home).map((one) => one.line)).toEqual(["exporting 40%"]);
  rows[0] = { id: "p1", state: "failed", progress: 0.85, path: "/x.mp4", updated_ms: Date.now(), error: "disk full" };
  await waits.lookAtWatches(app);
  expect(waits.readWatches(home)).toEqual([]);
  expect(events.recent(0).map((one) => `${one.severity} ${one.text}`)).toEqual(["error export of Boyfriends: failed: the export failed: disk full"]);
});

test("--timeout and --then's words: durations, joined flags, EDIT_* from the outcome", () => {
  expect(duration("2h")).toBe(7_200_000);
  expect(duration("1h30m")).toBe(5_400_000);
  expect(duration("45")).toBe(45_000);
  expect(duration("soon")).toBeNull();
  expect(joined(["render", "p1", "--effect", "case-papers", "--timeout", "2h", "--notify"])).toEqual(["render", "p1", "--effect=case-papers", "--timeout=2h", "--notify"]);
  expect(thenEnv({ what: "review", project: "p1" }, "Boyfriends", { state: "done", line: "https://x/r/1 v3", data: { url: "https://x/r/1", version: 3 } })).toMatchObject({ EDIT_WHAT: "review", EDIT_STATE: "done", EDIT_PROJECT: "p1", EDIT_PROJECT_NAME: "Boyfriends", EDIT_URL: "https://x/r/1", EDIT_VERSION: "3", EDIT_PATH: "" });
});

// ---------------------------------------------------------------- `edit wait` against a stand-in server

/** What the stand-in server's /api/wait does next: each request takes the first. */
let plays: ((send: (value: unknown) => void, close: () => void) => void)[] = [];
let up = true;
let fake: ReturnType<typeof Bun.serve>;
const savedTarget = { ...target };
const said: string[] = [];
const savedOut = out.progress;

/** A pid that isn't running any more. */
async function deadPid(): Promise<number> {
  const child = Bun.spawn(["true"]);
  await child.exited;
  return child.pid;
}

beforeAll(() => {
  fake = Bun.serve({
    port: 0,
    hostname: "127.0.0.1",
    fetch(request) {
      const url = new URL(request.url);
      if (!up) return new Response("down", { status: 503 });
      if (url.pathname === "/api/health") return Response.json({ name: "edit", machine: "test", version: "test", busy: [] });
      if (url.pathname !== "/api/wait") return new Response("no", { status: 404 });
      const play = plays.shift();
      if (play === undefined) return Response.json({ error: "wait for one of: render, export" }, { status: 400 });
      const encoder = new TextEncoder();
      return new Response(
        new ReadableStream({
          start(controller) {
            play(
              (value) => controller.enqueue(encoder.encode(`${JSON.stringify(value)}\n`)),
              () => controller.close(),
            );
          },
        }),
        { headers: { "content-type": "application/x-ndjson" } },
      );
    },
  });
  target.port = fake.port!;
  target.home = fs.mkdtempSync(path.join(os.tmpdir(), "edit-wait-home-"));
  out.progress = (line) => void said.push(line);
  waitTiming.backMs = 400;
  waitTiming.lookMs = 50;
});

afterAll(() => {
  void fake.stop(true);
  fs.rmSync(target.home, { recursive: true, force: true });
  Object.assign(target, savedTarget);
  out.progress = savedOut;
});

beforeEach(() => {
  plays = [];
  up = true;
  said.length = 0;
});

test("edit wait: done is exit 0 with its line; a failure is exit 1 at once with the reason; nothing to wait on is 2", async () => {
  plays.push((send, close) => {
    send({ hello: { pid: process.pid } });
    send({ status: { state: "pending", line: "exporting 40%" } });
    send({ end: { state: "done", line: "/Movies/Edit/Boyfriends.mp4", data: { path: "/Movies/Edit/Boyfriends.mp4" } } });
    close();
  });
  expect(await waitOn({ what: "export", project: "p1" }, null)).toEqual({ code: EXIT.done, outcome: { state: "done", line: "/Movies/Edit/Boyfriends.mp4", data: { path: "/Movies/Edit/Boyfriends.mp4" } } });
  expect(said.some((line) => line.endsWith("exporting 40%"))).toBe(true);
  plays.push((send, close) => {
    send({ hello: { pid: process.pid } });
    send({ event: { seq: 1, at: Date.now(), severity: "error", kind: "export", project: { id: "p1", name: "Boyfriends" }, text: "the export is waiting: disk full" } });
    send({ end: { state: "failed", line: "the export is waiting: disk full" } });
    close();
  });
  expect(await waitOn({ what: "export", project: "p1" }, null)).toMatchObject({ code: EXIT.failed, outcome: { line: "the export is waiting: disk full" } });
  plays.push((send, close) => {
    send({ hello: { pid: process.pid } });
    send({ end: { state: "none", line: "no export of it is running or just ended" } });
    close();
  });
  expect((await waitOn({ what: "export", project: "p1" }, null)).code).toBe(EXIT.none);
  // A refusal (a bad request) is nothing to wait on too.
  expect((await waitOn({ what: "export", project: "p1" }, null)).code).toBe(EXIT.none);
});

test("edit wait: the server stopping is said at once with its reason, and exit 3 when it doesn't come back", async () => {
  const pid = await deadPid();
  plays.push((send, close) => {
    send({ hello: { pid } });
    send({ status: { state: "pending", line: "exporting 85%" } });
    send({ event: { seq: 2, at: Date.now(), severity: "warn", kind: "server", project: null, text: `stopping (pid ${pid}): SIGTERM` } });
    up = false;
    close();
  });
  const waited = await waitOn({ what: "export", project: "p1" }, null);
  expect(waited.code).toBe(EXIT.gone);
  expect(waited.outcome.line).toContain(`Edit stopped (pid ${pid}): stopping (pid ${pid}): SIGTERM`);
  expect(said.some((line) => line.includes(`edit: Edit stopped (pid ${pid})`))).toBe(true);
});

test("edit wait: a server that comes back says so, and whether the work carried on", async () => {
  const pid = await deadPid();
  plays.push((send, close) => {
    send({ hello: { pid } });
    send({ status: { state: "pending", line: "exporting 85%" } });
    close();
  });
  plays.push((send, close) => {
    send({ hello: { pid: process.pid } });
    send({ status: { state: "pending", line: "exporting 86%" } });
    send({ end: { state: "done", line: "/Movies/Edit/Boyfriends.mp4" } });
    close();
  });
  expect((await waitOn({ what: "export", project: "p1" }, null)).code).toBe(EXIT.done);
  expect(said.some((line) => line.includes(`Edit is back (pid ${process.pid}, was ${pid})`))).toBe(true);
  expect(said.some((line) => line.endsWith("the work carried on: exporting 86%"))).toBe(true);
  // Back, and the work gone with the restart: a failure, not "nothing to wait on".
  const again = await deadPid();
  plays.push((send, close) => {
    send({ hello: { pid: again } });
    close();
  });
  plays.push((send, close) => {
    send({ hello: { pid: process.pid } });
    send({ end: { state: "none", line: "no export of it is running or just ended" } });
    close();
  });
  const lost = await waitOn({ what: "export", project: "p1" }, null);
  expect(lost.code).toBe(EXIT.failed);
  expect(lost.outcome.line).toStartWith("the work didn't carry on after the restart");
});

test("edit wait: --timeout ends it with exit 4 and what it was still doing", async () => {
  plays.push((send) => {
    send({ hello: { pid: process.pid } });
    send({ status: { state: "pending", line: "exporting 10%" } });
  });
  const waited = await waitOn({ what: "export", project: "p1" }, 200);
  expect(waited.code).toBe(EXIT.timeout);
  expect(waited.outcome.line).toContain("still exporting 10%");
});
