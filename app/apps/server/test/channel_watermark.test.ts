// A channel's watermark (Sphe, Nov 16: "show watermarks when available for
// that specific channel"): linked to the channel by its picture's Drive id,
// never its name. What the Export dialog is offered (GET /api/watermarks), and
// what an export of a channel's project carries: its channel's own to start on,
// any other logo when it's picked (the team, Dec 9); a project of no channel
// (V1) keeps the folder's pictures to pick from.

import { afterEach, expect, spyOn, test } from "bun:test";
import * as fs from "node:fs";
import * as nodePath from "node:path";

import * as channelMarks from "../src/channel_marks.ts";
import * as channels from "../src/channels.ts";
import { respond } from "../src/http/server.ts";
import * as reviews from "../src/reviews.ts";
import { buildRouter } from "../src/routes.ts";
import { fixtureHome } from "./helpers/home.ts";

const lanes = { ideas: "", thumbnails: "", script: "", edit: "" };
const channel = (key: string, title: string, watermark?: string | null): channels.Channel => ({
  key, youtubeId: null, handle: null, title, description: "", avatar: null, banner: null, uploads: null, subscribers: null, videos: null, views: null, country: null, publishedAt: null, fetchedAt: 0,
  narration: null, compilation: false, lanes, archived: false, addedBy: null, at: 0, ...(watermark === undefined ? {} : { watermark }),
});
const SI = channel("ch-6efba6498c", "Sam's Interrogations", "pic-si");
const GTA = channel("ch-bcbfe704b8", "GTA 6 Channel", null);
// A mamagi before watermarks says nothing of it: none.
const OLD = channel("ch-0c19c2bb19", "Sam's Bodycam");
const PICTURES = [
  channelMarks.channelOf({ id: "pic-si", name: "SI_watermark.png" }),
  channelMarks.channelOf({ id: "pic-ted", name: "InspectorTed_watermark_under.png" }),
  channelMarks.channelOf({ id: "pic-sb", name: "SB_watermark.png" }),
];

afterEach(() => {
  channels.useChannelsForTests([]);
  channelMarks.usePicturesForTests([]);
});

function home(name: string) {
  const fixture = fixtureHome(name);
  const router = buildRouter();
  const ask = async (method: string, path: string, body?: unknown) => {
    const response = (await respond(fixture.app, router, new Request(`http://localhost:7700${path}`, { method, headers: { host: "localhost:7700", "content-type": "application/json" }, ...(body === undefined ? {} : { body: JSON.stringify(body) }) }), null))!;
    return { status: response.status, body: (await response.json()) as Record<string, unknown> };
  };
  const project = async (title: string, key?: string) => {
    const id = fixture.app.store.create(title, { width: 1920, height: 1080, fps: 30 }).project.id;
    if (key !== undefined)
      await fixture.app.store.update(id, "test", (one) => {
        one.channel = key;
      });
    return id;
  };
  return { ...fixture, ask, project };
}

test("the dialog of a channel's project starts on its channel's logo, by the channel's name now, and offers the other logos after it (Dec 9); one with none starts on none", async () => {
  const { ask, project, cleanup } = home("watermark-offer");
  try {
    channels.useChannelsForTests([SI, GTA, OLD]);
    channelMarks.usePicturesForTests(PICTURES);
    const si = await project("Interrogation", SI.key);
    // Its own first, then the folder's pictures no channel has.
    const loose = [{ id: "pic-ted", code: "InspectorTed", name: "Inspector Ted" }, { id: "pic-sb", code: "SB", name: "SB" }];
    expect((await ask("GET", `/api/watermarks?project=${si}`)).body).toEqual({ channel: { key: SI.key, name: "Sam's Interrogations" }, channels: [{ id: "pic-si", code: "SI", name: "Sam's Interrogations" }, ...loose], usual: "pic-si" });
    // Renamed: the same logo, under its name now.
    channels.useChannelsForTests([{ ...SI, title: "Sam's Interrogation Room" }, GTA, OLD]);
    expect((await ask("GET", `/api/watermarks?project=${si}`)).body).toMatchObject({ channels: [{ id: "pic-si", name: "Sam's Interrogation Room" }, ...loose] });
    // The GTA 6 project that was given Sams Interrogations' by itself (Nov 16): it starts on none, with SI's to pick.
    channels.useChannelsForTests([SI, GTA, OLD]);
    expect((await ask("GET", `/api/watermarks?project=${await project("GTA", GTA.key)}`)).body).toEqual({ channel: { key: GTA.key, name: "GTA 6 Channel" }, channels: [{ id: "pic-si", code: "SI", name: "Sam's Interrogations" }, ...loose], usual: null });
    expect((await ask("GET", `/api/watermarks?project=${await project("Bodycam", OLD.key)}`)).body).toMatchObject({ usual: null });
    // Its picture gone from the folder: not offered, rather than a logo that can't be fetched.
    channelMarks.usePicturesForTests(PICTURES.filter((one) => one.id !== "pic-si"));
    expect((await ask("GET", `/api/watermarks?project=${si}`)).body).toMatchObject({ channels: loose, usual: null });
    // A channel this computer can't read is said, not taken for a project of no channel.
    channels.useChannelsForTests([]);
    expect((await ask("GET", `/api/watermarks?project=${si}`)).status).toBe(400);
  } finally {
    cleanup();
  }
});

test("a project of no channel (V1) picks from every picture in the folder as before, a linked one named by its channel", async () => {
  const { ask, project, cleanup } = home("watermark-v1");
  try {
    channelMarks.usePicturesForTests(PICTURES);
    const v1 = await project("Bodycam");
    // No channels read (V2 off, or none seen): the files' names, nothing to start on but the first.
    expect((await ask("GET", `/api/watermarks?project=${v1}`)).body).toEqual({
      channel: null,
      channels: [{ id: "pic-ted", code: "InspectorTed", name: "Inspector Ted" }, { id: "pic-sb", code: "SB", name: "SB" }, { id: "pic-si", code: "SI", name: "SI" }],
      usual: null,
    });
    // A picture linked to a channel this person sees: named by it, and the one to start on.
    channels.useChannelsForTests([SI, GTA]);
    expect((await ask("GET", "/api/watermarks")).body).toMatchObject({ channels: [{ name: "Inspector Ted" }, { name: "Sam's Interrogations" }, { name: "SB" }], usual: "pic-si" });
    // Seen by its label alone: its logo isn't named by it.
    channels.useChannelsForTests([{ ...SI, title: "Channel 3", masked: true }]);
    expect((await ask("GET", "/api/watermarks")).body).toMatchObject({ channels: [{ name: "Inspector Ted" }, { name: "SB" }, { name: "SI" }], usual: null });
  } finally {
    cleanup();
  }
});

test("a V1 dialog starts on the picture picked most on this computer", () => {
  channels.useChannelsForTests([SI]);
  expect(channelMarks.offerFor(null, PICTURES, ["pic-sb", "pic-ted", "pic-sb", "gone"]).usual).toBe("pic-sb");
  expect(channelMarks.offerFor(null, PICTURES, []).usual).toBe("pic-si");
});

test("an export of a channel's project carries the logo picked, a channel's at that channel's look now; a share with its own keeps following its channel; V1's the one picked", async () => {
  const { app, ask, project, home: dir, cleanup } = home("watermark-export");
  const asked: (string | undefined)[] = [];
  (app as unknown as { exports: unknown }).exports = { running: () => false, runningFor: () => null, cancel: () => false, start: async (..._args: unknown[]) => (asked.push((_args[5] as { watermark?: string }).watermark), "/tmp/out.mp4") };
  try {
    channels.useChannelsForTests([SI, GTA]);
    const si = await project("Interrogation", SI.key);
    const gta = await project("GTA", GTA.key);
    const v1 = await project("Bodycam");
    const markOf = async (id: string, watermark?: string) => {
      asked.length = 0;
      expect((await ask("POST", `/api/projects/${id}/export`, { drive: false, keepLocal: true, ...(watermark === undefined ? {} : { watermark }) })).status).toBe(200);
      expect(asked.length).toBe(1);
      return asked[0];
    };
    expect(await markOf(si, "pic-si")).toBe("pic-si");
    // An Inspector Ted edit of that channel with another logo picked (the team, Dec 9): that logo.
    expect(await markOf(si, "pic-ted")).toBe("pic-ted");
    expect(await markOf(si)).toBeUndefined();
    expect(await markOf(gta, "pic-si")).toBe("pic-si");
    expect(await markOf(v1, "pic-ted")).toBe("pic-ted");
    // Another channel's logo goes on at that channel's look as it is now, whatever look was sent.
    const look = { opacity: 0.25, size: 0.1, speed: 0.08, motion: false };
    channels.useChannelsForTests([{ ...SI, watermarkLook: look }, GTA]);
    expect(channels.watermarkFor({ channel: GTA.key }, "pic-si")).toBe("pic-si~0.25,0.1,0.08,0");
    expect(channels.watermarkFor({ channel: SI.key }, "pic-si")).toBe("pic-si~0.25,0.1,0.08,0");
    channels.useChannelsForTests([SI, GTA]);
    // The review's watermark, as the dialog and Home's Share read it: what each kept; "its channel's own" follows the channel.
    fs.writeFileSync(nodePath.join(dir, "reviews.json"), JSON.stringify({ cursor: 0, shared: {}, notes: {}, shareWatermark: { [gta]: "pic-si", [si]: channels.OWN_MARK, [v1]: "pic-sb" } }));
    expect(reviews.view(app, gta)).toMatchObject({ watermark: "pic-si" });
    expect(reviews.view(app, si)).toMatchObject({ watermark: "pic-si" });
    expect(reviews.view(app, v1)).toMatchObject({ watermark: "pic-sb" });
    // Its channel's logo taken off its page: its own is none now.
    channels.useChannelsForTests([{ ...SI, watermark: null }, GTA]);
    expect(reviews.view(app, si)).toMatchObject({ watermark: null });
    expect(channels.watermarkFor({ channel: SI.key }, undefined)).toBeUndefined();
    // What a share keeps: its channel's own as "its own", another picked as that one.
    channels.useChannelsForTests([SI, GTA]);
    expect(channels.isOwnMark({ channel: SI.key }, "pic-si~0.25,0.1,0.08,0")).toBe(true);
    expect(channels.isOwnMark({ channel: SI.key }, "pic-ted")).toBe(false);
    expect(channels.isOwnMark({ channel: GTA.key }, "pic-si")).toBe(false);
  } finally {
    cleanup();
  }
});

test("a watermark uploaded on the channel's page, at the channel's own look: offered and exported as one mark, read back the same", async () => {
  const { app, ask, project, cleanup } = home("watermark-upload");
  const asked: (string | undefined)[] = [];
  (app as unknown as { exports: unknown }).exports = { running: () => false, runningFor: () => null, cancel: () => false, start: async (..._args: unknown[]) => (asked.push((_args[5] as { watermark?: string }).watermark), "/tmp/out.mp4") };
  try {
    const sha = "c".repeat(64);
    const look = { opacity: 0.25, size: 0.1, speed: 0.08, motion: false };
    const UP = { ...channel("ch-310bffe9ef", "Cuffed & Caught", null), watermarkUpload: { sha256: sha, ext: "png" as const }, watermarkLook: look };
    channels.useChannelsForTests([UP, SI]);
    channelMarks.usePicturesForTests(PICTURES);
    const mark = `up/${UP.key}/${sha}.png~0.25,0.1,0.08,0`;
    expect(channels.markFor(UP)).toBe(mark);
    // The house look names none, so an older mark (a Drive id alone) is the same export.
    expect(channels.markFor(SI)).toBe("pic-si");
    expect(channels.markFor({ ...SI, watermarkLook: { opacity: 0.1, size: 0.14, speed: 0.04, motion: true } })).toBe("pic-si");
    expect(channels.markFor({ ...SI, watermarkLook: look })).toBe("pic-si~0.25,0.1,0.08,0");
    const id = await project("Compilation", UP.key);
    const offered = (await ask("GET", `/api/watermarks?project=${id}`)).body as { channels: { id: string; code: string; name: string }[]; usual: string };
    expect(offered).toMatchObject({ channel: { key: UP.key, name: "Cuffed & Caught" }, usual: mark });
    expect(offered.channels[0]).toEqual({ id: mark, code: "Cuffed & Caught", name: "Cuffed & Caught" });
    expect(offered.channels.map((one) => one.id)).toEqual([mark, "pic-si", "pic-ted", "pic-sb"]);
    expect((await ask("POST", `/api/projects/${id}/export`, { drive: false, keepLocal: true, watermark: mark })).status).toBe(200);
    expect(asked).toEqual([mark]);
    const { readMark } = await import("@edit/types/watermark");
    expect(readMark(mark)).toEqual({ picture: { kind: "upload", channel: UP.key, sha256: sha, ext: "png" }, look });
    expect(readMark("pic-si")).toEqual({ picture: { kind: "drive", id: "pic-si" }, look: { opacity: 0.1, size: 0.14, speed: 0.04, motion: true } });
    // Out of range or not a picture: not a mark.
    expect(readMark("pic-si~3,0.1,0.08,0")).toBeNull();
    expect(readMark("up/../x.png")).toBeNull();
  } finally {
    cleanup();
  }
});

test("a look as the channel page sends it: in range, rounded, and none when it's the house's", () => {
  expect(channels.lookOf({ opacity: 0.2, size: 0.12, speed: 0.06, motion: true })).toEqual({ opacity: 0.2, size: 0.12, speed: 0.06, motion: true });
  expect(channels.lookOf({ opacity: 0.12345, size: 0.12, speed: 0, motion: false })).toEqual({ opacity: 0.123, size: 0.12, speed: 0, motion: false });
  expect(channels.lookOf({ opacity: 0.1, size: 0.14, speed: 0.04, motion: true })).toBeNull();
  expect(channels.lookOf(null)).toBeNull();
  expect(() => channels.lookOf({ opacity: 2, size: 0.1, speed: 0.1, motion: true })).toThrow(/opacity is between/);
  expect(() => channels.lookOf({ opacity: 0.2 })).toThrow(/watermarkLook is/);
});

test("an uploaded picture is a PNG, a JPEG or a WebP, by its bytes", () => {
  expect(channelMarks.pictureType(new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0]))).toBe("png");
  expect(channelMarks.pictureType(new Uint8Array([0xff, 0xd8, 0xff, 0xe0]))).toBe("jpg");
  expect(channelMarks.pictureType(new TextEncoder().encode("RIFF\u0000\u0000\u0000\u0000WEBPVP8 "))).toBe("webp");
  expect(channelMarks.pictureType(new TextEncoder().encode("<svg xmlns=…"))).toBeNull();
});

test("GET and POST /api/channels/{key}/watermark/preview render a PNG over a channel's project or 1080p backdrop with optional look overrides", async () => {
  const fixture = home("watermark-preview");
  const { app, project, home: dir, cleanup } = fixture;
  try {
    const logoBytes = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0]);
    const sha = new Bun.CryptoHasher("sha256").update(logoBytes).digest("hex");
    fs.mkdirSync(`${dir}/cache/watermarks`, { recursive: true });
    fs.writeFileSync(`${dir}/cache/watermarks/${sha}.png`, logoBytes);
    const renderedProjects: { project: { tracks: { id: string }[]; clips: { track: string; opacity?: number; keyframes?: unknown }[] }; frames: number[] }[] = [];
    fixture.native.probe = (async () => ({ kind: "image", duration: 1, width: 800, height: 200, fps: 0, hasAudio: false })) as never;
    fixture.native.renderFrames = (async (request: { project: { json: string }; frames: number[] }) => {
      renderedProjects.push({ project: JSON.parse(request.project.json), frames: request.frames });
      return request.frames.map(() => ({ data: logoBytes, mime: "image/png" }));
    }) as never;
    const UP = { ...channel("ch-daily", "Daily Interrogation", null), watermarkUpload: { sha256: sha, ext: "png" as const }, watermarkLook: { opacity: 0.2, size: 0.14, speed: 0.04, motion: true } };
    const EMPTY = channel("ch-empty", "Empty Channel", null);
    channels.useChannelsForTests([UP, EMPTY]);
    const readSpy = spyOn(channels, "read").mockImplementation(async (key) => {
      const found = [UP, EMPTY].find((one) => one.key === key);
      if (found === undefined) throw new Error(`no channel ${key}`);
      return found;
    });
    try {
      const router = buildRouter();
      const raw = async (url: string, init?: RequestInit) => (await respond(app, router, new Request(url, { ...init, headers: { host: "localhost:7700", ...(init?.headers as Record<string, string> | undefined) } }), null))!;
      // No local project yet: composites onto a 1080p dark backdrop with look overrides.
      const backdropRes = await raw("http://localhost:7700/api/channels/ch-daily/watermark/preview?opacity=0.35&motion=false&time=5&max_size=640");
      expect(backdropRes.status).toBe(200);
      expect(backdropRes.headers.get("content-type")).toBe("image/png");
      expect(backdropRes.headers.get("x-edit-watermark-project")).toBeNull();
      expect(backdropRes.headers.get("x-edit-watermark-frame")).toBe("150");
      expect(JSON.parse(backdropRes.headers.get("x-edit-watermark-look")!)).toEqual({ opacity: 0.35, size: 0.14, speed: 0.04, motion: false });
      expect(channelMarks.pictureType(new Uint8Array(await backdropRes.arrayBuffer()))).toBe("png");
      // Still mode: opacity 0.35 and no bounce keyframes.
      const backdropMark = renderedProjects.at(-1)!.project.clips.find((c) => c.track.startsWith("watermark"));
      expect(backdropMark?.opacity).toBe(0.35);
      expect(backdropMark?.keyframes).toBeUndefined();

      // With a local project on the channel: composites onto that project without mutating it.
      const id = await project("7hpa4", UP.key);
      await app.store.update(id, "test", (p) => {
        p.clips.push({ id: "bg", track: p.tracks[0]!.id, type: "solid", name: "BG", color: "blue", start: 0, duration: 300, fade_in: 0, fade_out: 0, fill: [0.2, 0.2, 0.2, 1], opacity: 1 });
      });
      const projRes = await raw(`http://localhost:7700/api/channels/ch-daily/watermark/preview?project=${id}&frame=60&max_size=640`);
      expect(projRes.status).toBe(200);
      expect(projRes.headers.get("x-edit-watermark-project")).toBe(id);
      expect(projRes.headers.get("x-edit-watermark-frame")).toBe("60");
      expect(channelMarks.pictureType(new Uint8Array(await projRes.arrayBuffer()))).toBe("png");
      const projMark = renderedProjects.at(-1)!.project.clips.find((c) => c.track.startsWith("watermark"));
      expect(projMark?.opacity).toBe(0.2);
      expect(projMark?.keyframes).toBeDefined();
      // The saved project itself is untouched (no watermark track added).
      expect(app.store.get(id)!.project.tracks.some((t) => t.id.startsWith("watermark"))).toBe(false);

      // POST previews raw image bytes before uploading, even on a channel with no watermark yet.
      const postRes = await raw("http://localhost:7700/api/channels/ch-empty/watermark/preview?opacity=0.25&max_size=640", { method: "POST", body: logoBytes, headers: { "content-type": "image/png" } });
      expect(postRes.status).toBe(200);
      expect(channelMarks.pictureType(new Uint8Array(await postRes.arrayBuffer()))).toBe("png");
      expect(renderedProjects.at(-1)!.project.clips.find((c) => c.track.startsWith("watermark"))?.opacity).toBe(0.25);
      // GET on a channel with no watermark returns 404.
      const missingRes = await raw("http://localhost:7700/api/channels/ch-empty/watermark/preview");
      expect(missingRes.status).toBe(404);

      // MCP render_frame { watermark: true } composites the project's channel watermark in-memory without touching the edit.
      const { registerEditingTools } = await import("../src/edit_tools.ts");
      registerEditingTools();
      const { call } = await import("../src/mcp/index.ts");
      const rendered = await call(app, "render_frame", { frame: 60, max_size: 640, watermark: true }, id);
      expect(rendered.some((part) => part.type === "image")).toBe(true);
      expect(rendered.filter((part) => part.type === "text").map((part) => part.text).join("\n")).toContain("with channel watermark");
      expect(app.store.get(id)!.project.tracks.some((t) => t.id.startsWith("watermark"))).toBe(false);
      // Project on a channel with no watermark refuses clearly.
      const noMarkId = await project("NoMark", EMPTY.key);
      await expect(call(app, "render_frame", { frame: 0, watermark: true }, noMarkId)).rejects.toThrow(/no watermark set/i);
    } finally {
      readSpy.mockRestore();
    }
  } finally {
    cleanup();
  }
});
