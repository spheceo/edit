import { expect, spyOn, test } from "bun:test";

import * as fs from "node:fs";
import { defaultExportsDir, parent } from "../src/paths.ts";

import type { App } from "../src/app.ts";
import { ExportRegistry, exportCloud, resumeSnapshot } from "../src/exports.ts";
import * as jobs from "../src/jobs.ts";
import type { ExportOptions } from "../src/model.ts";
import { parseRange } from "../src/http/files.ts";
import type { Router } from "../src/http/router.ts";
import { respond } from "../src/http/server.ts";
import { useNative, wrap, type ExportJob, type Native } from "../src/native/index.ts";
import { createStub } from "../src/native/stub.ts";
import { buildRouter, fileStamp, reserveUpload } from "../src/routes.ts";
import { BUILD } from "../src/version.ts";
import { refusal } from "../src/folders.ts";
import { bindAddresses, parseSocketAddr, showAddress } from "../src/serve.ts";
import { defaultExportPath } from "../src/export_folder.ts";
import { fixtureHome, scratch } from "./helpers/home.ts";

test("the router serves the API's routes", () => {
  const served = buildRouter().list();
  expect(served.length).toBeGreaterThan(70);
  for (const route of ["GET /api/health", "GET /api/projects/{id}", "PUT /api/projects/{id}", "POST /mcp", "POST /api/projects/{id}/cloud/open"]) {
    expect(served).toContain(route);
  }
});

test("concurrent_uploads_reserve_different_names", async () => {
  const { dir, cleanup } = scratch("upload-names");
  try {
    const [a, b] = await Promise.all([reserveUpload(dir, "clip.mp4"), reserveUpload(dir, "clip.mp4")]);
    expect(a).not.toBe(b);
    expect(fs.existsSync(a) && fs.existsSync(b)).toBe(true);
    expect([a, b].sort()).toEqual([`${dir}/clip-2.mp4`, `${dir}/clip.mp4`]);
    expect(await reserveUpload(dir, "noext")).toBe(`${dir}/noext`);
    expect(await reserveUpload(dir, "noext")).toBe(`${dir}/noext-2`);
  } finally {
    cleanup();
  }
});

function request(path: string, init: RequestInit = {}): Request {
  const headers = new Headers(init.headers);
  headers.set("host", "localhost:7700");
  return new Request(`http://localhost:7700${path}`, { ...init, headers });
}

function client(app: App, router: Router<App> = buildRouter()) {
  const send = async (path: string, init: RequestInit = {}) => (await respond(app, router, request(path, init), null))!;
  const jsonBody = (method: string, value: unknown): RequestInit => ({
    method,
    headers: { "content-type": "application/json" },
    body: JSON.stringify(value),
  });
  return { send, jsonBody };
}


test("health answers from memory alone: it never reads the job table, so startup and resume work can't hold it", async () => {
  const { app, cleanup } = fixtureHome("server-health-no-io");
  const listed = spyOn(jobs, "list");
  try {
    const answer = await client(app).send("/api/health");
    expect(answer.status).toBe(200);
    expect(await answer.json()).toEqual({ machine: app.machine, name: "edit", version: BUILD, busy: [] });
    expect(listed).not.toHaveBeenCalled();
  } finally {
    listed.mockRestore();
    cleanup();
  }
});

test("projects: create, read, replace with a stale rev, delete; refusals worded", async () => {
  const { app, cleanup } = fixtureHome("server-projects");
  try {
    const { send, jsonBody } = client(app);
    expect(await (await send("/api/health")).json()).toEqual({ machine: app.machine, name: "edit", version: BUILD, busy: [] });
    const made = await send("/api/projects", jsonBody("POST", { name: "  Teen  ", width: 1080, height: 1920 }));
    const { rev, project } = (await made.json()) as { rev: number; project: { id: string; name: string; settings: unknown } };
    expect([rev, project.name, project.settings]).toEqual([1, "Teen", { width: 1080, height: 1920, fps: 30 }]);
    expect((await send("/api/projects", jsonBody("POST", { width: 2 }))).status).toBe(422);
    expect((await send("/api/projects", jsonBody("POST", { name: "x", style: "nope" }))).status).toBe(422);
    const listed = (await (await send("/api/projects")).json()) as { projects: { id: string }[] };
    expect(listed.projects.map((item) => item.id)).toContain(project.id);
    const got = (await (await send(`/api/projects/${project.id}`)).json()) as { rev: number; project: unknown };
    expect(got.rev).toBe(1);
    const renamed = { ...(got.project as object), name: "Renamed" };
    expect(await (await send(`/api/projects/${project.id}`, jsonBody("PUT", { base_rev: 1, project: renamed }))).json()).toEqual({ rev: 2 });
    const stale = await send(`/api/projects/${project.id}`, jsonBody("PUT", { base_rev: 1, project: renamed }));
    expect(stale.status).toBe(409);
    expect(await stale.json()).toMatchObject({ error: "conflict", rev: 2, project: { name: "Renamed" } });
    expect((await send(`/api/projects/nope`, jsonBody("PUT", { project: renamed }))).status).toBe(404);
    // Only what changed (patch.ts), against the revision it changes.
    const patch = { set: { name: "Patched" }, unset: [], lists: {} };
    expect(await (await send(`/api/projects/${project.id}`, jsonBody("PUT", { base_rev: 2, patch }))).json()).toEqual({ rev: 3 });
    expect(((await (await send(`/api/projects/${project.id}`)).json()) as { project: { name: string } }).project.name).toBe("Patched");
    const late = await send(`/api/projects/${project.id}`, jsonBody("PUT", { base_rev: 2, patch }));
    expect([late.status, ((await late.json()) as { rev: number }).rev]).toEqual([409, 3]);
    const misfit = { set: {}, unset: [], lists: { clips: { put: [{ no: "id" }], remove: [] } } };
    expect((await send(`/api/projects/${project.id}`, jsonBody("PUT", { base_rev: 3, patch: misfit }))).status).toBe(400);
    expect(await (await send(`/api/projects/nope`)).json()).toEqual({ error: "no such project" });
    const empty = await send(`/api/projects/${project.id}/import`, jsonBody("POST", { paths: [] }));
    expect([empty.status, await empty.json()]).toEqual([400, { error: "no paths" }]);
    expect(await (await send(`/api/projects/${project.id}`, { method: "DELETE" })).json()).toEqual({ ok: true });
    expect((await send(`/api/projects/${project.id}`, { method: "DELETE" })).status).toBe(404);
  } finally {
    cleanup();
  }
});

test("projects: direct creation ignores legacy hq field", async () => {
  const { app, cleanup } = fixtureHome("server-edit-format");
  try {
    const { send, jsonBody } = client(app);
    for (const body of [{ name: "Edit" }, { name: "Older caller", style: "courtroom", hq: false }]) {
      const made = await send("/api/projects", jsonBody("POST", body));
      expect(made.status).toBe(200);
      const reply = (await made.json()) as { project: Record<string, unknown> };
      expect("hq" in reply.project).toBe(false);
    }
  } finally {
    cleanup();
  }
});

test("byte ranges as ServeFile reads them", () => {
  expect(parseRange("bytes=0-99", 50)).toEqual([0, 49]);
  expect(parseRange("bytes=10-", 50)).toEqual([10, 49]);
  expect(parseRange("bytes=-5", 50)).toEqual([45, 49]);
  expect(parseRange("bytes=50-", 50)).toBe("unsatisfiable");
  expect(parseRange("bytes=0-1,4-5", 50)).toBe("unsatisfiable");
  expect(parseRange("items=0-1", 50)).toBeNull();
});

test("the file browser lists folders first, then media, without hidden files", async () => {
  const { dir, app, cleanup } = fixtureHome("server-fs");
  try {
    const folder = `${dir}/pick`;
    fs.mkdirSync(`${folder}/Zeta`, { recursive: true });
    fs.mkdirSync(`${folder}/alpha`);
    fs.writeFileSync(`${folder}/b.MP4`, "x");
    fs.writeFileSync(`${folder}/a.wav`, "xy");
    fs.writeFileSync(`${folder}/notes.txt`, "x");
    fs.writeFileSync(`${folder}/.secret.mp4`, "x");
    const { send } = client(app);
    const listed = (await (await send(`/api/fs?path=${encodeURIComponent(folder)}`)).json()) as {
      path: string;
      parent: string;
      entries: { name: string; dir: boolean; size: number }[];
      places: { name: string }[];
    };
    expect(listed.path).toBe(folder);
    expect(listed.parent).toBe(dir);
    expect(listed.entries.map((entry) => [entry.name, entry.dir])).toEqual([
      ["alpha", true],
      ["Zeta", true],
      ["a.wav", false],
      ["b.MP4", false],
    ]);
    expect(listed.places.at(-1)!.name).toBe("Home");
    expect(await (await send(`/api/fs?path=${encodeURIComponent(`${dir}/none`)}`)).json()).toEqual({ error: "folder not found" });
  } finally {
    cleanup();
  }
});

test("the file browser answers a folder it may not open as refused, staying on it, never as empty or missing", async () => {
  const { dir, app, cleanup } = fixtureHome("server-fs-refused");
  const kept = `${dir}/Documents`;
  try {
    fs.mkdirSync(`${kept}/inside`, { recursive: true });
    fs.chmodSync(kept, 0o000);
    const { send } = client(app);
    // Root reads anything: nothing to refuse.
    if (process.getuid?.() !== 0) {
      for (const path of [kept, `${kept}/inside`]) {
        const answer = await send(`/api/fs?path=${encodeURIComponent(path)}`);
        expect(answer.status).toBe(403);
        const body = (await answer.json()) as { error: string; refused: string; path: string; parent: string | null; places: { name: string }[] };
        expect(body.refused).toBe("permission");
        expect(body.path).toBe(path);
        expect(body.parent).toBe(parent(path));
        expect(body.error).toBe(`Edit isn't allowed to open ${path.split("/").at(-1)}`);
        expect(body.places.at(-1)!.name).toBe("Home");
      }
    }
  } finally {
    fs.chmodSync(kept, 0o755);
    cleanup();
  }
});

test("EPERM is macOS's privacy settings on a Mac, a plain permission elsewhere", () => {
  const perm = Object.assign(new Error("x"), { code: "EPERM" });
  const access = Object.assign(new Error("x"), { code: "EACCES" });
  expect(refusal(perm, "darwin")).toBe("privacy");
  expect(refusal(perm, "linux")).toBe("permission");
  expect(refusal(access, "darwin")).toBe("permission");
  expect(refusal(Object.assign(new Error("x"), { code: "ENOENT" }), "darwin")).toBeNull();
});

test("a new folder goes where the picker is, inside home, with a name a folder can have", async () => {
  const { dir, app, cleanup } = fixtureHome("server-fs-new");
  const was = process.env.HOME;
  process.env.HOME = fs.realpathSync(dir);
  try {
    const home = process.env.HOME;
    fs.mkdirSync(`${home}/Movies`);
    const { send, jsonBody } = client(app);
    const make = async (path: string, name: unknown) => {
      const answer = await send("/api/fs/folder", jsonBody("POST", { path, name }));
      return { status: answer.status, body: (await answer.json()) as { path?: string; error?: string } };
    };
    expect(await make(`${home}/Movies`, "  Renders ")).toEqual({ status: 200, body: { path: `${home}/Movies/Renders` } });
    // A folder in the one just made, given as ~/…
    expect(await make("~/Movies/Renders", "Shorts")).toEqual({ status: 200, body: { path: `${home}/Movies/Renders/Shorts` } });
    expect(fs.statSync(`${home}/Movies/Renders/Shorts`).isDirectory()).toBe(true);
    expect(await make(`${home}/Movies`, "Renders")).toEqual({ status: 409, body: { error: "There's already a folder called “Renders” here" } });
    fs.writeFileSync(`${home}/Movies/notes`, "x");
    expect(await make(`${home}/Movies`, "notes")).toEqual({ status: 409, body: { error: "There's already a file called “notes” here" } });
    for (const [name, error] of [
      ["", "Name the folder first"],
      ["   ", "Name the folder first"],
      [".", "A folder's name can't start with a dot"],
      ["..", "A folder's name can't start with a dot"],
      [".hidden", "A folder's name can't start with a dot"],
      ["a/b", "A folder's name can't have / or : in it"],
      ["a:b", "A folder's name can't have / or : in it"],
      ["a\u0000b", "That name has characters a folder can't have"],
      ["x".repeat(256), "That name is too long"],
    ]) {
      expect(await make(`${home}/Movies`, name)).toEqual({ status: 400, body: { error: error! } });
    }
    expect((await make(`${home}/Movies`, 7)).status).toBe(400);
    expect(await make(`${home}/none`, "x")).toEqual({ status: 404, body: { error: "folder not found" } });
    // Outside home, even through a link from inside it.
    const outside = fs.mkdtempSync(`${parent(home)}/outside-`);
    try {
      fs.symlinkSync(outside, `${home}/link`);
      for (const path of [outside, `${home}/link`, "/"]) expect(await make(path, "x")).toEqual({ status: 400, body: { error: "New folders go inside your home folder" } });
      expect(fs.readdirSync(outside)).toEqual([]);
    } finally {
      fs.rmSync(outside, { recursive: true, force: true });
    }
    expect(fs.readdirSync(`${home}/Movies`).sort()).toEqual(["Renders", "notes"]);
  } finally {
    process.env.HOME = was;
    cleanup();
  }
});

test("the privacy settings open only on a Mac", async () => {
  // On a Mac this would open System Settings on the machine running the tests.
  if (process.platform === "darwin") return;
  const { app, cleanup } = fixtureHome("server-fs-privacy");
  try {
    const { send } = client(app);
    const answer = await send("/api/fs/privacy", { method: "POST" });
    expect([answer.status, await answer.json()]).toEqual([400, { error: "Only a Mac has these settings" }]);
  } finally {
    cleanup();
  }
});

test("frames: a frame must be a number, and max a u32", async () => {
  const { app, store, cleanup } = fixtureHome("server-frame");
  try {
    const id = store.create("p", { width: 64, height: 36, fps: 30 }).project.id;
    const { send } = client(app);
    expect(await (await send(`/api/projects/${id}/frame/x.png`)).json()).toEqual({ error: "frame must be a number" });
    const max = await send(`/api/projects/${id}/frame/1.png?max=-1`);
    expect([max.status, await max.text()]).toEqual([400, "Failed to deserialize query string: invalid digit found in string"]);
    // The stub renders nothing: that's the renderer's failure, a 500 with its words.
    expect((await send(`/api/projects/${id}/frame/1.png`)).status).toBe(500);
  } finally {
    cleanup();
  }
});

/** A stand-in addon whose export writes a small file after `delay` ms (or waits to be cancelled). */
function exportingNative(delay: number): Native {
  const stub = createStub();
  return wrap({
    ...stub,
    exportPlan: () => ({ plan: { start: 0, end: 30, width: 64, height: 36, audio: false }, fps: 30 }),
    ExportJob: {
      start(job, onProgress): ExportJob {
        let cancelled = false;
        let stop = () => {};
        const stopped = new Promise<void>((resolve) => {
          stop = resolve;
        });
        const done = (async () => {
          onProgress(0.5);
          await Promise.race([Bun.sleep(delay), stopped]);
          if (cancelled) throw new Error("cancelled");
          fs.writeFileSync(job.output, "exported");
          return { seconds: delay / 1000, bytes: 8 };
        })();
        return {
          cancel: () => {
            cancelled = true;
            stop();
          },
          wait: () => done,
        };
      },
    },
  } as Native);
}

test("an export runs one at a time, tells clients how it goes, and only its file is handed out", async () => {
  const { dir, app, store, cleanup } = fixtureHome("server-export", { services: { exports: new ExportRegistry() } });
  const before = useNative(exportingNative(50));
  try {
    const id = store.create("Teen: the edit?", { width: 64, height: 36, fps: 30 }).project.id;
    const events: Record<string, unknown>[] = [];
    store.subscribe((event) => {
      if (event.type === "export") events.push(event);
    });
    const { send, jsonBody } = client(app);
    const output = `${dir}/out/teen`;
    const started = await send(`/api/projects/${id}/export`, jsonBody("POST", { path: output, options: { format: "h264" } }));
    const { path } = (await started.json()) as { path: string };
    expect(path).toBe(`${fs.realpathSync(dir)}/out/teen.mp4`);
    expect(await (await send("/api/exports/activity")).json()).toMatchObject([{ id, name: "Teen: the edit?", state: "running", path }]);
    const second = await send(`/api/projects/${id}/export`, jsonBody("POST", { path: output }));
    expect(await second.json()).toEqual({
      error: 'this project already has an export running (into teen.mp4): wait for it (wait {for: ["export"]}) or cancel it',
    });
    // An export carries on through an update (Nov 10), so it doesn't hold one: the ask goes on to the updater (none in tests).
    const busy = await send("/api/update", { method: "POST" });
    expect([busy.status, await busy.json()]).toEqual([400, { error: "updater.install is not available" }]);
    expect((await send(`/api/exports/file?path=${encodeURIComponent(path)}`)).status).toBe(404);
    while (app.exports.running()) await Bun.sleep(10);
    // Queued on entry (#116), then prep is said before the encode's progress (Nov 3: a share sat at 0% while it got ready).
    expect(events.map((event) => [event.state, event.phase ?? null])).toEqual([
      ["queued", null],
      ["running", "preparing the footage"],
      ["running", "starting the export"],
      ["running", null],
      ["done", null],
    ]);
    expect(events.at(-1)).toMatchObject({ id, path, progress: 1, bytes: 8, drive: false });
    const file = await send(`/api/exports/file?path=${encodeURIComponent(path)}`);
    expect([file.status, file.headers.get("content-disposition"), await file.text()]).toEqual([
      200,
      'attachment; filename="teen.mp4"',
      "exported",
    ]);
    // A finished export is not something to run again.
    expect((await send(`/api/projects/${id}/export/retry`, { method: "POST" })).status).toBe(400);
    // Cancelled: said so, and the file isn't one to hand out.
    useNative(exportingNative(5000));
    const other = (await (await send(`/api/projects/${id}/export`, jsonBody("POST", { path: `${dir}/b.mp4` }))).json()) as { path: string };
    expect(await (await send(`/api/projects/${id}/export/cancel`, { method: "POST" })).json()).toEqual({ cancelled: true });
    while (app.exports.running()) await Bun.sleep(10);
    expect(events.at(-1)).toMatchObject({ state: "cancelled", error: "cancelled" });
    expect(app.exports.exported(other.path)).toBe(false);
    // The cancelled export runs again, the same way.
    const retried = await send(`/api/projects/${id}/export/retry`, { method: "POST" });
    expect(retried.status).toBe(200);
    expect(app.exports.running()).toBe(true);
    expect(await (await send(`/api/projects/${id}/export/cancel`, { method: "POST" })).json()).toEqual({ cancelled: true });
    while (app.exports.running()) await Bun.sleep(10);
    expect(await (await send(`/api/projects/${id}/export/cancel`, { method: "POST" })).json()).toEqual({ cancelled: false });
    // The default name: the project's, made safe, in the exports folder.
    const project = store.get(id)!.project;
    expect(defaultExportPath(store, project)).toBe(`${defaultExportsDir()}/Teen_ the edit_.mp4`);
  } finally {
    useNative(before);
    cleanup();
  }
});

test("the Share dialog's Export leaves the file in the exports folder and sends no copy of it to the cloud", async () => {
  const { dir, app, store, cleanup } = fixtureHome("server-export-here", { services: { exports: new ExportRegistry() } });
  const before = useNative(exportingNative(20));
  const sent: string[] = [];
  const spies = [
    spyOn(exportCloud, "enabled").mockReturnValue(true),
    spyOn(exportCloud, "upload").mockImplementation(async (_path: string, key: string) => void sent.push(key)),
    spyOn(exportCloud, "head").mockImplementation(async () => ({ size: 8 })),
  ];
  try {
    const id = store.create("Kept here", { width: 64, height: 36, fps: 30 }).project.id;
    const { send, jsonBody } = client(app);
    fs.mkdirSync(`${dir}/exports`);
    expect((await send("/api/exports/folder", jsonBody("POST", { path: `${dir}/exports` }))).status).toBe(200);
    // What the page sends (api.exportHere): no path, so the exports folder; no Drive; kept here.
    const started = await send(`/api/projects/${id}/export`, jsonBody("POST", { options: { format: "h264" }, drive: false, keepLocal: true }));
    const { path } = (await started.json()) as { path: string };
    expect(path).toBe(`${fs.realpathSync(dir)}/exports/Kept here.mp4`);
    while (app.exports.running()) await Bun.sleep(10);
    await Bun.sleep(40);
    expect(fs.readFileSync(path, "utf8")).toBe("exported");
    expect(sent).toEqual([]);
    // Any other export's copy goes up, as before.
    await send(`/api/projects/${id}/export`, jsonBody("POST", { path: `${dir}/exports/again.mp4`, drive: false }));
    while (app.exports.running()) await Bun.sleep(10);
    for (let tries = 0; tries < 100 && sent.length === 0; tries++) await Bun.sleep(10);
    expect(sent).toEqual([`edit/exports/${id}/again.mp4`]);
  } finally {
    for (const spy of spies) spy.mockRestore();
    useNative(before);
    cleanup();
  }
});

test("an export a restart cuts short carries on with the timeline it was asked for", async () => {
  const { dir, home, store, cleanup } = fixtureHome("server-export-snapshot");
  const before = useNative(exportingNative(5000));
  const registry = new ExportRegistry(home);
  try {
    const id = store.create("Asked for", { width: 64, height: 36, fps: 30 }).project.id;
    await registry.start(store, null as never, store.get(id)!.project, { format: "h264" } as ExportOptions, `${dir}/a.mp4`);
    // Editing goes on while it runs, then the server stops.
    await store.update(id, "ui", (project) => void (project.name = "Edited since"));
    const job = (JSON.parse(fs.readFileSync(`${home}/jobs.json`, "utf8")) as jobs.Job[]).find((one) => one.kind === "export")!;
    expect(resumeSnapshot(home, id, job.args)?.name).toBe("Asked for");
    // Only the file Edit keeps for that project is read.
    expect(resumeSnapshot(home, "other", job.args)).toBeNull();
    expect(resumeSnapshot(home, id, { ...job.args, snapshot: `${home}/projects/${id}.json` })).toBeNull();
    // Ended (here cancelled): the snapshot goes with the job.
    registry.cancel(id);
    while (registry.running()) await Bun.sleep(10);
    expect(fs.existsSync(String(job.args.snapshot))).toBe(false);
  } finally {
    useNative(before);
    cleanup();
  }
});

test("addresses parse as Rust's SocketAddr and show the same", () => {
  expect(bindAddresses("0.0.0.0", 7700).map(showAddress)).toEqual(["0.0.0.0:7700"]);
  expect(bindAddresses("[::1]", 7700).map(showAddress)).toEqual(["[::1]:7700"]);
  // A host name isn't an address: nothing to listen on.
  expect(bindAddresses("localhost", 7700)).toEqual([]);
  // Never the Tailscale IP by itself: other devices come in through `tailscale serve` (Nov 4).
  expect(bindAddresses(null, 7799).map(showAddress)).toEqual(["127.0.0.1:7799"]);
  expect(parseSocketAddr("256.1.1.1:80")).toBeNull();
  expect(parseSocketAddr("::1:80")).toBeNull();
});

test("a file's stamp is its length and modification time in hex", () => {
  const { dir, cleanup } = scratch("stamp");
  try {
    fs.writeFileSync(`${dir}/f`, "x".repeat(255));
    fs.utimesSync(`${dir}/f`, 1_700_000_000, 1_700_000_000.5);
    expect(fileStamp(`${dir}/f`)).toBe(`ff-${(1_700_000_000_500).toString(16)}`);
    expect(fileStamp(`${dir}/none`)).toBeNull();
  } finally {
    cleanup();
  }
});
