// take_voice.ts (#45): every narration take Edit speaks keeps the voice that read it, on its media and on its cut-in
// in the writer's script; the audit flags a take not in its channel's voice now (voice_mismatch), and revoice_cut_in
// speaks it again in the channel's voice; a take with no record is an "unknown voice", found once among this
// machine's voice-overs when its file is one of their takes.

import { afterAll, afterEach, beforeAll, expect, test } from "bun:test";
import * as fs from "node:fs";

import * as channels from "../src/channels.ts";
import { narrationLines } from "../src/cli_narration.ts";
import { FIXABLE } from "../src/edit_tools.ts";
import type { Project } from "../src/model.ts";
import { layOut } from "../src/script.ts";
import * as takeVoice from "../src/take_voice.ts";
import * as tools from "../src/tools.ts";
import { timing as transcribeTiming } from "../src/transcribe.ts";
import { generate, revoice, timing as voiceoverTiming } from "../src/voiceover.ts";
import { fixtureHome } from "./helpers/home.ts";
import { MockServer, scribeAnswer } from "./mocks/server.ts";

const CHANNEL = {
  key: "felons", youtubeId: "UC" + "a".repeat(22), handle: "felons", title: "Female Felons", description: "", avatar: null, banner: null, uploads: null, subscribers: 1, videos: 1, views: 1, country: null, publishedAt: null, fetchedAt: 0,
  narration: { kind: "voice" as const, id: "v-old", name: "Old voice" }, compilation: false, lanes: { ideas: "", thumbnails: "", script: "", edit: "" }, archived: false, addedBy: null, at: 0,
};

const ffmpeg = Bun.which("ffmpeg");
let mock: MockServer;
let restore: () => void;

beforeAll(() => {
  mock = MockServer.start();
  restore = mock.useEnv({ EDIT_RELAY_TOKEN: undefined });
  transcribeTiming.instant = true;
  voiceoverTiming.sleep = () => Bun.sleep(5);
  tools.forget();
});

afterAll(() => {
  restore();
  mock.stop();
});

afterEach(() => channels.useChannelsForTests([]));

test("a take's voice is said, a recording is a recording, and only a known take in another voice than the channel's is flagged", () => {
  channels.useChannelsForTests([{ ...CHANNEL, narration: { kind: "voice", id: "v-new", name: "Sphe's voice" } }]);
  const project = {
    channel: "felons",
    media: [
      { id: "old", name: "Case (voice-over) - Cut-in 1.mp3", path: "/a.mp3", kind: "audio", duration: 2, width: 0, height: 0, fps: 0, has_audio: true, spoken_by: { voice_id: "v-old", voice_name: "Old voice", model: "eleven_v4", made_ms: Date.UTC(2026, 10, 23, 12) } },
      { id: "new", name: "Case (voice-over) - Cut-in 2 (t1).mp3", path: "/b.mp3", kind: "audio", duration: 2, width: 0, height: 0, fps: 0, has_audio: true, spoken_by: { voice_id: "v-new", voice_name: "Sphe's voice", model: "eleven_v4", made_ms: 0 } },
      { id: "before", name: "Case (voice-over) - Cut-in 3.mp3", path: "/c.mp3", kind: "audio", duration: 2, width: 0, height: 0, fps: 0, has_audio: true },
      { id: "rec", name: "Narration take 4.wav", path: "/d.wav", kind: "audio", duration: 2, width: 0, height: 0, fps: 0, has_audio: true },
    ],
    clips: ["old", "new", "before", "rec"].map((media, index) => ({ id: `c-${media}`, type: "audio", track: "a1", media, start: index * 90, duration: 60, source_in: 0, speed: 1, volume_db: 0, mutes: [], fade_in: 0, fade_out: 0 })),
    script: { blocks: ["old", "new", "before", "rec"].map((media) => ({ kind: "narration", text: media, voiceover: `c-${media}` })) },
  } as unknown as Project;
  const rows = takeVoice.cutInVoices(project);
  expect(rows.map((row) => [row.cut_in, row.voice, row.mismatch])).toEqual([
    [1, "Old voice · eleven_v4 · Nov 23, 2026", true],
    [2, "Sphe's voice · eleven_v4", false],
    [3, "unknown voice", false],
    [4, "recording", false],
  ]);
  expect(takeVoice.mismatches(project)).toEqual([
    {
      kind: "voice_mismatch", cut_in: 1, clip: "c-old", start: 0, end: 60, voice: "Old voice · eleven_v4 · Nov 23, 2026", channel_voice: "Sphe's voice",
      fix: "revoice_cut_in cut_in=1 (speaks it again in Sphe's voice, the channel's voice now), then mute_house_words",
    },
  ]);
  expect(FIXABLE).toContain("voice_mismatch");
  // A project of no channel, or of a channel narrated by a recording, is never flagged.
  expect(takeVoice.mismatches({ ...project, channel: undefined })).toEqual([]);
  channels.useChannelsForTests([{ ...CHANNEL, narration: { kind: "recorded" } }]);
  expect(takeVoice.mismatches(project)).toEqual([]);
});

test.skipIf(ffmpeg === null || Bun.which("ffprobe") === null)(
  "takes keep the voice that spoke them; after the channel's voice changes they're flagged, and revoicing speaks them in the new one",
  async () => {
    channels.useChannelsForTests([CHANNEL]);
    const { app, dir, cleanup } = fixtureHome("take-voice");
    try {
      const tone = `${dir}/tone.mp3`;
      const longer = `${dir}/longer.mp3`;
      expect(Bun.spawnSync([ffmpeg!, "-v", "error", "-f", "lavfi", "-i", "sine=f=440:d=2", "-c:a", "libmp3lame", tone]).exitCode).toBe(0);
      expect(Bun.spawnSync([ffmpeg!, "-v", "error", "-f", "lavfi", "-i", "sine=f=440:d=4", "-c:a", "libmp3lame", longer]).exitCode).toBe(0);
      const spoken: { voice_id: string }[] = [];
      mock.on("POST", "/v1/speech", (request) => {
        const body = request.json() as { voice_id: string };
        spoken.push(body);
        // The new voice is slower: its take is twice as long, past what speed alone fits.
        return new Response(fs.readFileSync(body.voice_id === "v-new" ? longer : tone), { headers: { "content-type": "audio/mpeg" } });
      });
      const lines = ["Police arrived at the house", "Then the call came in"];
      let heard = 0;
      mock.on("POST", "/v1/transcribe", () => Response.json(scribeAnswer(lines[heard++ % lines.length]!.split(" "))));
      const id = app.store.create("Case", { width: 1920, height: 1080, fps: 30 }).project.id;
      await app.store.update(id, "test", (project) => {
        project.channel = "felons";
        project.script = { blocks: lines.map((text) => ({ kind: "narration" as const, text })) };
        layOut(project);
      });
      const before = Date.now();
      await generate(app, id);
      let project = app.store.get(id)!.project;
      expect(spoken.map((one) => one.voice_id)).toEqual(["v-old", "v-old"]);
      for (const media of project.media) {
        expect(media.spoken_by).toMatchObject({ voice_id: "v-old", voice_name: "Old voice", model: "eleven_v4" });
        expect(media.spoken_by!.made_ms).toBeGreaterThanOrEqual(before);
      }
      expect(takeVoice.mismatches(project)).toEqual([]);

      // The channel's voice changes (Nov 23): the takes are flagged, and revoicing one speaks it in the new voice.
      channels.useChannelsForTests([{ ...CHANNEL, narration: { kind: "voice", id: "v-new", name: "Sphe's voice" } }]);
      expect(takeVoice.mismatches(project).map((issue) => issue.cut_in)).toEqual([1, 2]);
      const done = (await revoice(app, id, 1, null)) as { voice: string };
      expect(spoken.at(-1)!.voice_id).toBe("v-new");
      expect(done.voice).toStartWith("Sphe's voice · eleven_v4");
      project = app.store.get(id)!.project;
      expect(takeVoice.mismatches(project).map((issue) => issue.cut_in)).toEqual([2]);
      // Its voice-over speaks in the channel's voice from now on.
      const voice = app.voices.get((app.voices.list()[0] as { id: string }).id);
      expect(voice.voice.voice_id).toBe("v-new");
    } finally {
      cleanup();
    }
  },
);

test.skipIf(ffmpeg === null || Bun.which("ffprobe") === null)("a take with no record is found once among this machine's voice-overs by its file", async () => {
  const { app, dir, cleanup } = fixtureHome("take-voice-fill");
  try {
    const tone = `${dir}/tone.mp3`;
    expect(Bun.spawnSync([ffmpeg!, "-v", "error", "-f", "lavfi", "-i", "sine=f=440:d=2", "-c:a", "libmp3lame", tone]).exitCode).toBe(0);
    mock.on("POST", "/v1/speech", () => new Response(fs.readFileSync(tone), { headers: { "content-type": "audio/mpeg" } }));
    const id = app.store.create("Old", { width: 1920, height: 1080, fps: 30 }).project.id;
    const voice = app.voices.forProject("Old (voice-over)", id, [["One line.", "Cut-in 1"]], "v-made");
    const made = await app.voices.generate(voice.id, voice.lines[0]!.id);
    const take = made.lines[0]!.takes[0]!;
    const copy = `${dir}/Old (voice-over) - Cut-in 1.mp3`;
    fs.copyFileSync(app.voices.takePath(voice.id, take.id), copy);
    await app.store.update(id, "test", (project) => {
      project.media.push({ id: "m1", name: "Old (voice-over) - Cut-in 1.mp3", path: copy, kind: "audio", duration: 2, width: 0, height: 0, fps: 0, has_audio: true });
    });
    expect(takeVoice.said(app.store.get(id)!.project.media[0])).toBe("unknown voice");
    // Its save refused once (another computer edits it): looked for again at the next read.
    const update = app.store.update.bind(app.store);
    app.store.update = (() => Promise.reject(new Error("held elsewhere"))) as typeof app.store.update;
    await takeVoice.fill(app, id);
    expect(app.store.get(id)!.project.media[0]!.spoken_by).toBeUndefined();
    app.store.update = update;
    await takeVoice.fill(app, id);
    expect(app.store.get(id)!.project.media[0]!.spoken_by).toEqual({ voice_id: "v-made", model: "eleven_v4", made_ms: take.created_ms });
  } finally {
    cleanup();
  }
});

test("edit project says one voice in a line, and each voice's cut-ins when they differ", () => {
  const row = (cut_in: number, name: string | null, mismatch = false, media: string | null = "m") =>
    ({ cut_in, text: "", media, voice: name ?? "unknown voice", spoken_by: name === null ? null : { voice_id: name, voice_name: name }, mismatch });
  const channel_voice = { id: "Sphe's voice", name: "Sphe's voice" };
  expect(narrationLines({ channel_voice, cut_ins: [row(1, "Sphe's voice"), row(2, "Sphe's voice"), row(3, null, false, null)] })).toEqual(["Narration: 2 cut-ins, all Sphe's voice (the channel's)"]);
  expect(narrationLines({ channel_voice, cut_ins: [row(1, "Sphe's voice"), row(2, "Old voice", true), row(3, "Old voice", true), row(4, null), row(5, "Sphe's voice")] })).toEqual([
    "Narration:",
    "  Sphe's voice (the channel's): cut-ins 1, 5",
    "  Old voice (not the channel's voice, Sphe's voice: revoice_cut_in speaks them again): cut-ins 2–3",
    "  unknown voice: cut-in 4",
  ]);
  expect(narrationLines({ channel_voice: null, cut_ins: [] })).toEqual([]);
});

test.skipIf(ffmpeg === null || Bun.which("ffprobe") === null)(
  "a voice-over keeps the voice it was made in unless its channel's narrator is known here: offline, or of no channel, its missing cut-ins aren't spoken in a style's voice",
  async () => {
    channels.useChannelsForTests([]);
    const { app, dir, cleanup } = fixtureHome("take-voice-unknown-channel");
    try {
      const tone = `${dir}/tone.mp3`;
      expect(Bun.spawnSync([ffmpeg!, "-v", "error", "-f", "lavfi", "-i", "sine=f=440:d=2", "-c:a", "libmp3lame", tone]).exitCode).toBe(0);
      const spoken: string[] = [];
      mock.on("POST", "/v1/speech", (request) => {
        spoken.push((request.json() as { voice_id: string }).voice_id);
        return new Response(fs.readFileSync(tone), { headers: { "content-type": "audio/mpeg" } });
      });
      const lines = ["Police arrived at the house"];
      mock.on("POST", "/v1/transcribe", () => Response.json(scribeAnswer(lines[0]!.split(" "))));
      for (const channel of ["felons", undefined]) {
        const id = app.store.create("Case", { width: 1920, height: 1080, fps: 30 }).project.id;
        await app.store.update(id, "test", (project) => {
          project.style = "courtroom";
          if (channel !== undefined) project.channel = channel;
          project.script = { blocks: lines.map((text) => ({ kind: "narration" as const, text })) };
          layOut(project);
        });
        // Its voice-over was made in the channel's voice (or the one picked for it) on another day.
        app.voices.forProject("Case (voice-over)", id, [[lines[0]!, "Cut-in 1"]], "v-picked");
        await generate(app, id);
        expect(spoken.at(-1)).toBe("v-picked");
        expect(app.store.get(id)!.project.media[0]!.spoken_by!.voice_id).toBe("v-picked");
      }
    } finally {
      cleanup();
    }
  },
);
