// `edit frames`, `edit clip` and `edit thumb` with `--on <machine> | --anywhere` (made_farm.ts): each sent to the farm
// as its own task kind with what it asks and what placing it counts, never run here as a task; on the farm, frames
// drawn by the route `edit frames` uses here and put up one by one, a clip exported as `edit clip` here exports it and
// put up, a thumbnail's turn sent to its Claude there, followed to its end and its drawing kept; a file put up fetched
// by its key here; and the CLI's flags. Convex's side (the kinds, placing and claiming) is tested in the accounts repo
// (test/farm.test.ts).

import { afterEach, expect, spyOn, test } from "bun:test";
import * as fs from "node:fs";
import * as path from "node:path";

import "../src/cli.ts";
import type { App } from "../src/app.ts";
import * as cloud from "../src/cloud.ts";
import { target } from "../src/cli_client.ts";
import { bringMade, farmOf, frameName, run as makeCli } from "../src/cli_make.ts";
import type { Backend } from "../src/farm/backend.ts";
import { createTask, routes as farmRoutes } from "../src/farm/routes.ts";
import type { Claimed, TaskIo } from "../src/farm/worker.ts";
import { respond } from "../src/http/server.ts";
import { clipOnFarm, framesOnFarm, isMadeKey, madeFolder, madeHooks, thumbOnFarm } from "../src/made_farm.ts";
import { buildRouter } from "../src/routes.ts";
import * as seams from "../src/seams.ts";
import { fixtureHome } from "./helpers/home.ts";
import { clip, media } from "./helpers/model.ts";

const restore: (() => void)[] = [];
afterEach(() => {
  for (const one of restore.splice(0).reverse()) one();
});

/** A stand-in for Convex's farm: `create` answers placed on studio. */
function fakeFarm() {
  const calls: { name: string; args: Record<string, unknown> }[] = [];
  const backend = {
    query: async () => null,
    mutation: async (name: string, args: Record<string, unknown>) => {
      calls.push({ name, args });
      return { taskId: String(args.taskId), shortId: String(args.shortId), state: "placed", machine: "studio", why: null };
    },
    watch: () => () => {},
  } as unknown as Backend;
  return { backend, calls };
}

/** Prod's relay (not dev Edit's), for the test. */
function asProd(): void {
  const before = process.env.EDIT_RELAY_URL;
  delete process.env.EDIT_RELAY_URL;
  restore.push(() => (before === undefined ? delete process.env.EDIT_RELAY_URL : (process.env.EDIT_RELAY_URL = before)));
}

/** A project with a minute of 30 fps video on its timeline, in the cloud. */
async function project(f: ReturnType<typeof fixtureHome>): Promise<string> {
  const id = f.store.create("Making", { width: 64, height: 36, fps: 30 }).project.id;
  const track = f.store.get(id)!.project.tracks.find((one) => one.kind === "video")!.id;
  await f.store.update(id, "test", (project) => {
    project.media.push(media({ id: "m", name: "source", path: f.dir + "/source.mp4", kind: "video", duration: 60, cloud: { source: "sha256:aa", original: "edit/originals/sha256/aa/source.mp4", proxy: "edit/proxies/aa.mp4", size: 7_000_000 } }));
    project.clips.push(clip({ id: "a", track, start: 0, duration: 1800, type: "video", media: "m" }));
  });
  const synced = spyOn(seams.cloudProjects, "synced").mockReturnValue({ rev: 1, dirty: false });
  restore.push(() => synced.mockRestore());
  return id;
}

const io = (steps: string[] = []): TaskIo => ({ signal: new AbortController().signal, progress: (fraction, step) => steps.push(`${Math.round(fraction * 100)}% ${step ?? ""}`), log: () => {}, waiting: () => {} });
const claimed = (kind: string, args: unknown, projectId?: string): Claimed => ({ taskId: "T", shortId: "abcde", owner: "sphe", kind, ...(projectId === undefined ? {} : { projectId }), what: kind, args: JSON.stringify(args), needs: "small", estimates: { seconds: 1, memoryBytes: 0, footageBytes: 0 } }) as Claimed;

/** This server's routes answered on a port, as `local` calls them on a farm machine. */
function serve(app: App): () => void {
  const router = buildRouter();
  const server = Bun.serve({ port: 0, hostname: "127.0.0.1", fetch: async (request) => (await respond(app, router, request, null)) ?? new Response("no", { status: 404 }) });
  const port = app.port;
  (app as { port: number }).port = server.port!;
  return () => {
    (app as { port: number }).port = port;
    void server.stop(true);
  };
}

test("--on/--anywhere: frames and a clip go to the farm as their own kinds, with what they ask and what placing counts; never as a task here", async () => {
  const f = fixtureHome("made-farm");
  restore.push(f.cleanup);
  asProd();
  const farm = fakeFarm();
  const id = await project(f);
  const frames = await createTask(f.app, farm.backend, { kind: "frames", project: id, anywhere: true, frames: { start: 300, end: 600, every: 30, prefix: "abcde-" } });
  expect(frames).toMatchObject({ state: "placed", machine: "studio" });
  const made = farm.calls[0]!.args;
  expect(made).toMatchObject({ kind: "frames", projectId: id, what: "Frames 300–600 every 30", estimates: { seconds: 2, footageBytes: 7_000_000 } });
  expect(made.pinned).toBeUndefined();
  expect(made.encoder).toBeUndefined();
  expect(JSON.parse(String(made.args))).toEqual({ start: 300, end: 600, every: 30, prefix: "abcde-" });

  await createTask(f.app, farm.backend, { kind: "clip", project: id, on: "studio", clip: { start: 300, end: 900, name: "abcde 0-10-0-30.mp4" } });
  expect(farm.calls[1]!.args).toMatchObject({ kind: "clip", pinned: "studio", what: "Clip 300–900", estimates: { seconds: 20, footageBytes: 7_000_000 } });
  expect(JSON.parse(String(farm.calls[1]!.args.args))).toEqual({ start: 300, end: 900, name: "abcde 0-10-0-30.mp4" });

  // Here (not asked elsewhere, or on this machine by name), they run as `edit frames`/`edit clip` always have: never a task.
  await expect(createTask(f.app, farm.backend, { kind: "frames", project: id, frames: { start: 0, end: 30, every: 1, prefix: "" } })).rejects.toThrow(/only with --on/);
  await expect(createTask(f.app, farm.backend, { kind: "clip", project: id, on: f.app.machine, clip: { start: 0, end: 30, name: "x.mp4" } })).rejects.toThrow(/only with --on/);
  // What they ask, checked.
  await expect(createTask(f.app, farm.backend, { kind: "frames", project: id, anywhere: true, frames: { start: 30, end: 30, every: 1, prefix: "" } })).rejects.toThrow(/Say which stretch/);
  await expect(createTask(f.app, farm.backend, { kind: "clip", project: id, anywhere: true, clip: { start: 0, end: 30, name: "../x.mp4" } })).rejects.toThrow(/Say which stretch/);
  expect(farm.calls).toHaveLength(2);
});

test("--on/--anywhere: a thumbnail's turn goes with no project, only to the farm, and never from dev Edit", async () => {
  const f = fixtureHome("made-farm-thumb");
  restore.push(f.cleanup);
  asProd();
  const farm = fakeFarm();
  await createTask(f.app, farm.backend, { kind: "thumb", anywhere: true, thumb: { thumb: "th1", text: "  Make it  from the guide. ", images: ["i1"] } });
  const made = farm.calls[0]!.args;
  expect(made).toMatchObject({ kind: "thumb", what: "Make it from the guide.", estimates: { seconds: 300, footageBytes: 0 } });
  expect(made.projectId).toBeUndefined();
  expect(JSON.parse(String(made.args))).toEqual({ thumb: "th1", text: "Make it  from the guide.", images: ["i1"] });
  await expect(createTask(f.app, farm.backend, { kind: "thumb", thumb: { thumb: "th1", text: "x", images: [] } })).rejects.toThrow(/only with --on/);
  await expect(createTask(f.app, farm.backend, { kind: "thumb", anywhere: true, thumb: { thumb: "th1", text: " ", images: [] } })).rejects.toThrow(/what to tell its Claude/);
  process.env.EDIT_RELAY_URL = "https://edit-relay-dev.example";
  await expect(createTask(f.app, farm.backend, { kind: "thumb", anywhere: true, thumb: { thumb: "th1", text: "x", images: [] } })).rejects.toThrow(/dev Edit/);
  expect(farm.calls).toHaveLength(1);
});

test("on the farm: frames drawn by the route edit frames uses here, each put up under the task's folder as here it's named", async () => {
  const f = fixtureHome("made-farm-frames");
  restore.push(f.cleanup);
  const id = await project(f);
  restore.push(serve(f.app));
  const drawn: number[][] = [];
  f.native.renderFrames = (async (request: { frames: number[] }) => {
    drawn.push(request.frames);
    return request.frames.map((frame) => ({ data: new TextEncoder().encode(`png ${frame}`) }));
  }) as never;
  const ups: { file: string; key: string; bytes: string }[] = [];
  const upload = madeHooks.upload;
  madeHooks.upload = async (file, key) => void ups.push({ file, key, bytes: fs.readFileSync(file, "utf8") });
  restore.push(() => (madeHooks.upload = upload));
  const steps: string[] = [];
  const out = await framesOnFarm(f.app, claimed("frames", { start: 0, end: 1500, every: 30, prefix: "abcde-" }, id), io(steps));
  const folder = `edit/farm-snapshots/${id}/made/abcde/`;
  expect(out).toEqual({ folder, count: 50 });
  expect(madeFolder(id, "abcde")).toBe(folder);
  // Two passes (24 a pass, as edit frames asks here), every frame up once, named as edit frames names it here.
  expect(drawn.map((one) => one.length)).toEqual([24, 24, 2]);
  expect(ups).toHaveLength(50);
  expect(ups[1]).toMatchObject({ key: folder + frameName("abcde-", 30), bytes: "png 30" });
  expect(ups.every((one) => isMadeKey(one.key))).toBe(true);
  // Its copies there are gone (each once it's up, the folder as it ends).
  expect(fs.existsSync(path.dirname(ups[0]!.file))).toBe(false);
  expect(steps.at(-1)).toBe("100% 50 of 50 frames up");
  await expect(framesOnFarm(f.app, claimed("frames", { start: 0 }, id), io())).rejects.toThrow(/incomplete/);
});

test("on the farm: a clip exported as edit clip exports it here (that stretch, kept there alone), put up, and its copy removed", async () => {
  const f = fixtureHome("made-farm-clip");
  restore.push(f.cleanup);
  const id = await project(f);
  const asked: Record<string, unknown>[] = [];
  const exported = madeHooks.export;
  madeHooks.export = async (_app, project, share, args) => {
    asked.push({ project, ...args });
    share.progress(0.5, "exporting");
    fs.writeFileSync(String(args.path), "mp4 bytes");
    return { path: String(args.path) };
  };
  restore.push(() => (madeHooks.export = exported));
  const ups: string[] = [];
  const upload = madeHooks.upload;
  madeHooks.upload = async (file, key, progress) => {
    expect(fs.readFileSync(file, "utf8")).toBe("mp4 bytes");
    progress?.(9, 9);
    ups.push(key);
  };
  restore.push(() => (madeHooks.upload = upload));
  const steps: string[] = [];
  const out = await clipOnFarm(f.app, claimed("clip", { start: 300, end: 900, name: "abcde 0-10-0-30.mp4" }, id), io(steps));
  expect(asked).toHaveLength(1);
  expect(asked[0]).toMatchObject({ project: id, options: { range: [300, 900], chapters: [] }, keepLocal: true });
  expect(path.basename(String(asked[0]!.path))).toBe("abcde 0-10-0-30.mp4");
  expect(out).toEqual({ folder: `edit/farm-snapshots/${id}/made/abcde/`, name: "abcde 0-10-0-30.mp4", bytes: 9 });
  expect(ups).toEqual([`edit/farm-snapshots/${id}/made/abcde/abcde 0-10-0-30.mp4`]);
  expect(fs.existsSync(String(asked[0]!.path))).toBe(false);
  // The export's bar is the first 90%, the upload the rest.
  expect(steps).toEqual(["45% exporting", "90% putting it up", "100% putting it up"]);
});

test("on the farm: a thumbnail's turn sent once its pictures show there, followed to its end, its drawing kept; a failed turn fails the task", async () => {
  // A stand-in for the farm machine's Edit: the thumbnail's routes as the app calls them.
  let images: { id: string }[] = [];
  let looks = 0;
  let run: Record<string, unknown> | null = null;
  const seen: string[] = [];
  let outcome: "done" | "failed" = "done";
  const server = Bun.serve({
    port: 0,
    hostname: "127.0.0.1",
    async fetch(request) {
      const url = new URL(request.url);
      seen.push(`${request.method} ${url.pathname}`);
      if (url.pathname === "/api/thumbnails/th1" && request.method === "GET") {
        looks++;
        // Its copy there a moment behind: the picture shows on the second look.
        if (looks === 2) images = [{ id: "i1" }];
        if (run !== null && run.state === "running" && looks > 4) run = { ...run, state: outcome, ...(outcome === "failed" ? { error: "OpenArt refused" } : {}) };
        return Response.json({ thumb: { id: "th1", images, design: { layers: [{}] }, run, chat: run === null ? [] : [{ role: "claude", at: Date.now(), text: "Made it." }] } });
      }
      if (url.pathname === "/api/thumbnails/th1/chat") {
        expect(await request.json()).toEqual({ text: "Make it from the guide.", images: ["i1"] });
        run = { state: "running", startedAt: Date.now(), step: "Claude is working" };
        return Response.json({ ok: true });
      }
      if (url.pathname === "/api/thumbnails/th1/render") return new Response(new Uint8Array([1, 2, 3]), { headers: { "content-type": "image/png" } });
      return new Response("no", { status: 404 });
    },
  });
  restore.push(() => server.stop(true));
  const app = { port: server.port, apiToken: null } as unknown as App;
  const realSetTimeout = globalThis.setTimeout;
  // The turn's looks every 2 s, at once here.
  globalThis.setTimeout = ((fn: () => void, _ms?: number) => realSetTimeout(fn, 1)) as typeof setTimeout;
  restore.push(() => (globalThis.setTimeout = realSetTimeout));
  const steps: string[] = [];
  const task = claimed("thumb", { thumb: "th1", text: "Make it from the guide.", images: ["i1"] });
  expect(await thumbOnFarm(app, task, io(steps))).toEqual({ thumb: "th1", said: "Made it." });
  expect(seen.filter((one) => one !== "GET /api/thumbnails/th1")).toEqual(["POST /api/thumbnails/th1/chat", "GET /api/thumbnails/th1/render"]);
  expect(steps).toContain("0% waiting for the thumbnail");
  expect(steps).toContain("0% Claude is working");

  outcome = "failed";
  looks = 0;
  run = null;
  await expect(thumbOnFarm(app, task, io())).rejects.toThrow(/Claude's turn failed: OpenArt refused/);
});

test("a file a farm task put up is fetched by its key; only such a key is presigned; the CLI's --on/--anywhere checked", async () => {
  const f = fixtureHome("made-farm-get");
  restore.push(f.cleanup);
  const head = spyOn(cloud, "head").mockImplementation(async (key: string) => (key.endsWith("f000030.png") ? { size: 4 } : null) as never);
  const presign = spyOn(cloud, "presign").mockImplementation(async (key: string) => `https://r2.example/${key}`);
  restore.push(() => (head.mockRestore(), presign.mockRestore()));
  const { Router } = await import("../src/http/router.ts");
  const router = new Router<App>();
  farmRoutes(router);
  const get = async (key: string) => {
    const request = new Request(`http://localhost:7700/api/farm/made?key=${encodeURIComponent(key)}`);
    request.headers.set("host", "localhost:7700");
    return (await respond(f.app, router, request, null))!;
  };
  const key = "edit/farm-snapshots/p1-1/made/abcde/abcde-f000030.png";
  expect(await (await get(key)).json()).toEqual({ url: `https://r2.example/${key}`, bytes: 4 });
  expect((await get("edit/farm-snapshots/p1-1/made/abcde/abcde-f000060.png")).status).toBe(404);
  expect((await get("edit/exports/p1-1/Edit.mp4")).status).toBe(400);
  expect((await get("edit/farm-snapshots/p1-1/made/abcde/../x.png")).status).toBe(400);

  // The CLI fetches it into --out by its own name, through the running Edit.
  const server = Bun.serve({
    port: 0,
    hostname: "127.0.0.1",
    fetch(request: Request): Response {
      const url = new URL(request.url);
      if (url.pathname === "/api/health") return Response.json({ name: "edit", machine: "test", version: "0", busy: [] });
      if (url.pathname === "/api/farm/made") return Response.json({ url: `${url.origin}/file`, bytes: 4 });
      if (url.pathname === "/file") return new Response("png!");
      return new Response("no", { status: 404 });
    },
  });
  const was = { ...target };
  target.port = server.port!;
  target.home = path.join(f.dir, "cli-home");
  try {
    const file = await bringMade(key, path.join(f.dir, "out"), () => {});
    expect(file).toBe(path.join(f.dir, "out", "abcde-f000030.png"));
    expect(fs.readFileSync(file, "utf8")).toBe("png!");
  } finally {
    Object.assign(target, was);
    void server.stop(true);
  }

  const flags = (on?: string, anywhere = false) => ({ has: (name: string) => (name === "on" && on !== undefined) || (name === "anywhere" && anywhere), get: (name: string) => (name === "on" && on !== "" ? on : undefined) });
  expect(farmOf(flags())).toBe(null);
  expect(farmOf(flags(" studio "))).toEqual({ on: "studio" });
  expect(farmOf(flags(undefined, true))).toEqual({ anywhere: true });
  expect(() => farmOf(flags("studio", true))).toThrow(/give one of them/);
  expect(() => farmOf(flags(""))).toThrow(/--on names one of your machines/);
  // The commands refuse both at once before asking anything.
  const exit = spyOn(process, "exit").mockImplementation(((code?: number) => {
    throw new Error(`exit ${code}`);
  }) as never);
  const said = spyOn(console, "error").mockImplementation(() => {});
  restore.push(() => (exit.mockRestore(), said.mockRestore()));
  await expect(makeCli(["clip", "proj", "0-10", "--on", "studio", "--anywhere"])).rejects.toThrow("exit 1");
  expect(String(said.mock.calls.at(-1)?.[0])).toMatch(/give one of them/);
});
