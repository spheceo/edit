// A case takes all of its footage, however long (Sphe, Nov 18: for a good script every recording has to be
// considered). Writer's limits, 60 recordings and 20 hours a case and 10 hours a recording, stopped JJ's 48-recording,
// 23.4-hour Drive folder as "too_much"; a folder over them now comes in whole. Drive's lengths here are what it
// claims (the limits were read from them); the files are short.

import { afterAll, beforeAll, expect, test } from "bun:test";
import * as fs from "node:fs";
import { join } from "node:path";


import * as macSpeech from "../../src/mac_speech.ts";
import { diskHooks } from "../../src/storage.ts";
import * as tools from "../../src/tools.ts";
import { timing } from "../../src/transcribe.ts";
import * as captionTurns from "../../src/writer/caption_turns.ts";
import * as drive from "../../src/writer/drive.ts";
import * as jobs from "../../src/jobs.ts";
import * as imports from "../../src/writer/imports.ts";
import * as store from "../../src/writer/store.ts";
import { fixtureHome } from "../helpers/home.ts";
import { MockServer } from "../mocks/server.ts";

const ffmpeg = Bun.which("ffmpeg");
const HOUR = 3_600_000;
const FOLDER = "1WholeCaseFolder0000000001";
const URL_ = `https://drive.google.com/drive/folders/${FOLDER}`;
/** 29 hours as Drive claims them, the second over the ten hours a recording took. */
const CLAIMED = [9 * HOUR, 11 * HOUR, 9 * HOUR];
const ids = CLAIMED.map((_, n) => `1WholeCaseFile00000000000${n}`);
let mock: MockServer;
let restore: () => void;
let bytes: Uint8Array[] = [];

beforeAll(() => {
  mock = MockServer.start();
  restore = mock.useEnv({ EDIT_RELAY_TOKEN: undefined });
  timing.instant = true;
  tools.forget();
  macSpeech.timing.helper = null;
  drive.hooks.accessToken = async () => "mock-access-token";
  captionTurns.asking.ask = () => async () => {
    throw new Error("no Claude in tests");
  };
  if (ffmpeg === null) return;
  const dir = fs.mkdtempSync(join(process.env.TMPDIR ?? "/tmp", "whole-case-src-"));
  bytes = CLAIMED.map((_, n) => {
    const out = join(dir, `${n}.mp4`);
    const made = Bun.spawnSync([ffmpeg, "-v", "error", "-f", "lavfi", "-i", `color=c=blue:s=64x36:d=${2 + n}`, "-f", "lavfi", "-i", `sine=frequency=${300 + n * 50}:d=${2 + n}`, "-shortest", "-c:v", "libx264", "-c:a", "aac", out]);
    expect(made.exitCode).toBe(0);
    return new Uint8Array(fs.readFileSync(out));
  });
  mock.on("GET", `/www.googleapis.com/drive/v3/files/${FOLDER}`, () => Response.json({ name: "Whole case" }));
  mock.on("GET", "/www.googleapis.com/drive/v3/files", (request) =>
    Response.json({
      files: (request.query.get("q") ?? "").includes(FOLDER)
        ? CLAIMED.map((ms, n) => ({ id: ids[n], name: `Recording ${n + 1}.mp4`, mimeType: "video/mp4", size: String(bytes[n]!.length), videoMediaMetadata: { durationMillis: String(ms) } }))
        : [],
    }),
  );
  mock.on("GET", /^\/www\.googleapis\.com\/drive\/v3\/files\/1WholeCaseFile\d+$/, (request) => {
    const n = ids.indexOf(request.path.split("/").pop()!);
    if (request.query.get("alt") !== "media") return Response.json({ id: ids[n], name: `Recording ${n + 1}.mp4`, size: String(bytes[n]!.length) });
    const from = Number(/^bytes=(\d+)-/.exec(request.headers.get("range") ?? "")?.[1] ?? 0);
    const body = bytes[n]!.slice(from);
    return new Response(body, { status: from > 0 ? 206 : 200, headers: { "content-type": "video/mp4", ...(from > 0 ? { "content-range": `bytes ${from}-${bytes[n]!.length - 1}/${bytes[n]!.length}` } : {}) } });
  });
});
afterAll(() => {
  macSpeech.timing.helper = undefined;
  restore();
  mock.stop();
});

/** Each recording's real length, as the case's clock holds it. */
const lengths = () => CLAIMED.map((_, n) => (2 + n) * 1000);

test.skipIf(ffmpeg === null)("a Drive folder over Writer's limits (29 hours claimed, one recording of 11) comes in whole, without asking", async () => {
  const { app, cleanup } = fixtureHome("whole-case");
  try {
    const data = store.dataDir(app.store.home);
    const done = await imports.fromDrive(app, data, URL_, null, null, null);
    expect(done.status).toBe("ready");
    expect(done.decision).toBeUndefined();
    expect(done.parts?.map((part) => part.durationMs).map((ms) => Math.round(ms / 1000) * 1000)).toEqual(lengths());
    expect(done.words.length).toBeGreaterThan(0);
  } finally {
    cleanup();
  }
}, 120_000);

/** A script as an Edit from before Nov 18 left it: stopped over a case's limits, its recordings listed, nothing come down yet. */
test("a case's room is counted by its length: its pieces, and the preview they're joined into or the longest recordings' stretches", () => {
  // Three recordings of 9, 11 and 9 hours: 29 h of pieces at ~450 MB an hour, and the three in stretches at once (more than the preview).
  expect(imports.previewRoom(CLAIMED.map((claimedMs) => ({ size: 1e9, claimedMs }))) / 1e9).toBeCloseTo(29 * 0.45 + 29 * 1.116, 1);
  // Nov 18's 26-hour case, measured at 25.4 GB besides its recordings.
  expect(imports.previewRoom([12, 2, 2, 2, 2, 2, 2, 2].map((hours) => ({ size: 1e9, claimedMs: hours * HOUR }))) / 1e9).toBeCloseTo(26 * 0.45 + 16 * 1.116, 1);
  // Many short recordings: the preview beside its pieces.
  expect(imports.previewRoom(Array.from({ length: 100 }, () => ({ size: 1e9, claimedMs: 5 * 60_000 }))) / 1e9).toBeCloseTo(2 * 100 * 5 * 60_000 * 125 / 1e9, 3);
  // A recording Drive gives no length for: a fifth of its size, as before.
  expect(imports.previewRoom([{ size: 5e9, claimedMs: null }])).toBe(2e9);
});

test.skipIf(ffmpeg === null)("a long case a Mac has no room for waits before anything comes down, with the numbers, and goes on by itself once there's room", async () => {
  const { app, cleanup } = fixtureHome("whole-case-room");
  const free = diskHooks.free;
  diskHooks.free = () => 20e9;
  try {
    const data = store.dataDir(app.store.home);
    const before = mock.calls("/www.googleapis.com/drive/v3/files/").filter((call) => call.query.get("alt") === "media").length;
    const waiting = await imports.fromDrive(app, data, URL_, null, null, null);
    expect(waiting.status).toBe("processing");
    expect(imports.progress().find((one) => one.id === waiting.id)?.detail).toMatch(/^This import needs about \d+(?:\.\d+)? GB free and this (Mac|computer) has 20 GB\..* Edit goes on by itself once there's room/);
    expect(jobs.get(app.store.home, jobs.keyOf("script", waiting.id))).toMatchObject({ state: "waiting", args: { waiting_on: "room" } });
    expect(mock.calls("/www.googleapis.com/drive/v3/files/").filter((call) => call.query.get("alt") === "media").length).toBe(before);
  } finally {
    diskHooks.free = free;
    cleanup();
  }
}, 60_000);
