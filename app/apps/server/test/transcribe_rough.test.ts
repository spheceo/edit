// The agent's `transcribe` on a file whose only words are YouTube's captions (#100): Scribe hears it, the rough
// words replaced, instead of answering "ready" and changing nothing; asked again, nothing is paid for twice.

import { afterAll, beforeAll, expect, spyOn, test } from "bun:test";

import * as fs from "node:fs";
import { join } from "node:path";

import type { App } from "../src/app.ts";
import { dispatch } from "../src/mcp/index.ts";
import "../src/captions_tools.ts";
import type { Media, Project } from "../src/model.ts";
import * as seams from "../src/seams.ts";
import * as tools from "../src/tools.ts";
import * as transcribe from "../src/transcribe.ts";
import { fixtureHome, scratch } from "./helpers/home.ts";
import { MockServer, scribeAnswer } from "./mocks/server.ts";

let mock: MockServer;
let restore: () => void;
let clips: { dir: string; cleanup(): void };
let tape: string;
const LENGTH = 40;

beforeAll(() => {
  mock = MockServer.start();
  restore = mock.useEnv({ EDIT_RELAY_TOKEN: "cloud-token" });
  transcribe.timing.instant = true;
  clips = scratch("transcribe-rough");
  tape = join(clips.dir, "interrogation.m4a");
  const made = Bun.spawnSync([tools.ffmpeg(), "-hide_banner", "-v", "error", "-y", "-f", "lavfi", "-i", `sine=frequency=440:duration=${LENGTH}`, "-c:a", "aac", "-ac", "1", "-b:a", "32k", tape]);
  if (made.exitCode !== 0) throw new Error(`ffmpeg: ${made.stderr.toString()}`);
}, 60_000);

afterAll(() => {
  clips.cleanup();
  restore();
  mock.stop();
});

async function call(app: App, name: string, args: Record<string, unknown>): Promise<string> {
  const reply = (await dispatch(app, { id: 1, method: "tools/call", params: { name, arguments: args } }, null)) as { result: { content: { text: string }[]; isError: boolean } };
  if (reply.result.isError) throw new Error(reply.result.content[0]!.text);
  return reply.result.content[0]!.text;
}

const sent = () => mock.calls("/v1/transcribe", "POST").length;

test("transcribe on a tape with only YouTube's captions has Scribe hear it, replacing them; asked again, nothing more is paid", async () => {
  const { app, store, cleanup } = fixtureHome("transcribe-rough");
  const names = spyOn(seams.research, "caseNames").mockResolvedValue([]);
  try {
    const media: Media = { id: "m6", name: "interrogation.m4a", path: tape, kind: "audio", duration: LENGTH, width: 0, height: 0, fps: 0, has_audio: true };
    // YouTube's captions, kept as the free first words: one voice for everything, nothing heard by Scribe.
    const captions: transcribe.Transcript = { model: "youtube-captions", language: "en", words: [{ text: "typhoon", start: 1, end: 1.5 }], heard: [], rough: "youtube-captions" };
    fs.mkdirSync(join(app.media.paths(tape).transcript, ".."), { recursive: true });
    fs.writeFileSync(app.media.paths(tape).transcript, transcribe.serialize(captions));
    const live = store.create("k2irl", { width: 1920, height: 1080, fps: 30 });
    const project = structuredClone(live.project) as Project;
    project.media = [media];
    await store.replace(project.id, null, project, "test");

    mock.on("POST", "/v1/transcribe", () => Response.json(scribeAnswer(["Where", "were", "you?"])));
    const before = sent();
    const answer = await call(app, "transcribe", { project_id: project.id, media_id: "m6" });
    expect(answer).toContain("Scribe heard all of it");
    expect(answer).toContain("youtube-captions");
    expect(sent()).toBe(before + 1);
    const now = JSON.parse(fs.readFileSync(app.media.paths(tape).transcript, "utf8")) as transcribe.Transcript;
    expect(now.model).not.toBe("youtube-captions");
    expect(now.words.map((word) => word.text)).toEqual(["Where", "were", "you?"]);
    expect(now.words.every((word) => word.speaker === "speaker_0")).toBe(true);
    expect(transcribe.hearsAll(now, [[0, LENGTH]])).toBe(true);

    // Asked again: Scribe's words already, nothing sent.
    expect(await call(app, "transcribe", { project_id: project.id, media_id: "m6" })).toContain("Scribe heard all of it already");
    expect(sent()).toBe(before + 1);
  } finally {
    names.mockRestore();
    cleanup();
  }
}, 60_000);

test("transcribe for a stretch of a captions-only tape hears that stretch only, once", async () => {
  const { app, store, cleanup } = fixtureHome("transcribe-rough-stretch");
  const names = spyOn(seams.research, "caseNames").mockResolvedValue([]);
  try {
    const media: Media = { id: "m6", name: "interrogation.m4a", path: tape, kind: "audio", duration: LENGTH, width: 0, height: 0, fps: 0, has_audio: true };
    const captions: transcribe.Transcript = { model: "youtube-captions", language: "en", words: [{ text: "lease", start: 20, end: 20.5 }], heard: [], rough: "youtube-captions" };
    fs.mkdirSync(join(app.media.paths(tape).transcript, ".."), { recursive: true });
    fs.writeFileSync(app.media.paths(tape).transcript, transcribe.serialize(captions));
    const live = store.create("zegcy", { width: 1920, height: 1080, fps: 30 });
    const project = structuredClone(live.project) as Project;
    project.media = [media];
    await store.replace(project.id, null, project, "test");

    mock.on("POST", "/v1/transcribe", () => Response.json(scribeAnswer(["Release", "option."])));
    const before = sent();
    expect(await call(app, "transcribe", { project_id: project.id, media_id: "m6", start: 18, end: 24 })).toContain("Scribe heard 18–24s");
    expect(sent()).toBe(before + 1);
    const now = JSON.parse(fs.readFileSync(app.media.paths(tape).transcript, "utf8")) as transcribe.Transcript;
    expect(now.rough).toBe("youtube-captions");
    expect(transcribe.hearsAll(now, [[18, 24]])).toBe(true);
    expect(await call(app, "transcribe", { project_id: project.id, media_id: "m6", start: 19, end: 23 })).toContain("already");
    expect(sent()).toBe(before + 1);
  } finally {
    names.mockRestore();
    cleanup();
  }
}, 60_000);
