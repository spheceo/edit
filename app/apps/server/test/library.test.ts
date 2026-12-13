// library.ts's tests, and the library against the mock Drive: its listing,
// sign-in, downloads and the sound tools.

import { afterAll, afterEach, beforeAll, expect, test } from "bun:test";

import { base, google, googleThrough, protocols } from "../src/endpoints.ts";
import * as library from "../src/library.ts";
import { cleanNote, curl, encode, notes, quote, spanLevels } from "../src/library.ts";
import { dispatch } from "../src/mcp/index.ts";
import { registerMediaTools } from "../src/media_tools.ts";
import type { AudioClip, Project } from "../src/model.ts";
import { fixtureHome } from "./helpers/home.ts";
import { MockServer } from "./mocks/server.ts";

let mock: MockServer;
let restore: () => void;

beforeAll(() => {
  mock = MockServer.start();
  restore = mock.useEnv({
    GOOGLE_DRIVE_CLIENT_ID: "id",
    GOOGLE_DRIVE_CLIENT_SECRET: "secret",
    GOOGLE_DOCS_REFRESH_TOKEN: "refresh",
    EDIT_LIBRARY_FOLDER: "root",
    EDIT_RELAY_TOKEN: undefined,
  });
  registerMediaTools();
});

afterAll(() => {
  restore();
  mock.stop();
});

afterEach(() => {
  library.forgetAnswers();
});

test("notes_drop_labels_and_sources", () => {
  expect(cleanNote("Hit 2: Epidemic Sound")).toBeNull();
  expect(cleanNote(" Whoosh 1, very low volume: Epidemic Sound")).toBe("very low volume");
  expect(cleanNote("End of Luck, first ~9 seconds, good for intros: Epidemic Sound")).toBe(
    "End of Luck, first ~9 seconds, good for intros",
  );
  expect(cleanNote("Dark and slow: Epidemic Sound")).toBe("Dark and slow");
});

test("index_notes_by_id_and_file", () => {
  const index =
    "MUSIC & SFX LIBRARY\n\n[Music / Investigative]\nOut There - Out To The World.wav\nSource note: First ~20 seconds: Epidemic Sound\nSource: https://www.epidemicsound.com/x/\nDrive file: https://drive.google.com/file/d/16fhcGN-KYu/view?usp=drivesdk\n\n[Sound effects / Hits]\nBoom.wav\nSource note: Hit 3: Epidemic Sound\n";
  const found = notes(index);
  expect(found.get("16fhcGN-KYu")).toBe("First ~20 seconds");
  expect(found.get("Out There - Out To The World.wav")).toBe("First ~20 seconds");
  expect(found.has("Boom.wav")).toBe(false);
});

test("curl_config_values_cannot_add_lines", () => {
  expect(quote('a"b\\c')).toBe('"a\\"b\\\\c"');
  expect(() => quote("token\nheader = evil")).toThrow("a Google Drive setting contains a control character");
});

test("stand_ins_take_every_google_host", () => {
  const drive = "https://www.googleapis.com/drive/v3/files?q=x";
  expect(googleThrough(null, drive)).toBe(drive);
  expect(protocols(null)).toBe("=https");
  const stand = () => base(" http://127.0.0.1:7900/ ");
  expect(base("")).toBeNull();
  expect(googleThrough(stand(), drive)).toBe("http://127.0.0.1:7900/www.googleapis.com/drive/v3/files?q=x");
  expect(googleThrough(stand(), "https://oauth2.googleapis.com/token")).toBe("http://127.0.0.1:7900/oauth2.googleapis.com/token");
  expect(protocols(stand())).toBe("=http,https");
  expect(protocols("https://mock.example")).toBe("=https");
});

test("query values are encoded byte by byte", () => {
  expect(encode("'root' in parents and trashed = false")).toBe("%27root%27%20in%20parents%20and%20trashed%20%3D%20false");
  expect(encode("é~")).toBe("%C3%A9~");
});

test("a short sound is measured by its loudest moment, a long one integrated", () => {
  expect(spanLevels({ integrated: -20, loudest: -12, peak: -3 }, 10)).toEqual([-20, -3]);
  expect(spanLevels({ integrated: -20, loudest: -12, peak: -3 }, 2)).toEqual([-12, -3]);
  expect(spanLevels({ integrated: -80, loudest: -12, peak: -3 }, 10)).toEqual([-12, -3]);
  expect(() => spanLevels({ integrated: -80, loudest: -75, peak: -60 }, 10)).toThrow("that stretch of the sound is silent");
});

/** The library's folders on the mock Drive: Music / Investigative and Sound effects / Hits, an index and a guide. */
function driveFolders(): void {
  const files: Record<string, unknown[]> = {
    root: [
      { id: "music", name: "Music", mimeType: "application/vnd.google-apps.folder" },
      { id: "sfx", name: "Sound effects", mimeType: "application/vnd.google-apps.folder" },
      { id: "index", name: "index.txt", mimeType: "text/plain" },
      { id: "guide", name: "Usage guide", mimeType: "application/vnd.google-apps.document" },
    ],
    music: [{ id: "investigative", name: "Investigative", mimeType: "application/vnd.google-apps.folder" }],
    investigative: [
      { id: "song", name: "Out There - Epidemic Sound.wav", mimeType: "audio/wav", size: "2048", md5Checksum: "abcdef0123456789" },
    ],
    sfx: [{ id: "hits", name: "Hits", mimeType: "application/vnd.google-apps.folder" }],
    hits: [
      { id: "boom", name: "Boom.wav", mimeType: "audio/wav", size: "100", md5Checksum: "0011223344556677" },
      { id: "readme", name: "Readme.pdf", mimeType: "application/pdf" },
    ],
  };
  mock.on("GET", "/www.googleapis.com/drive/v3/files", (request) => {
    const folder = /'([^']+)' in parents/.exec(request.query.get("q") ?? "")?.[1] ?? "";
    return Response.json({ files: files[folder] ?? [] });
  });
  mock.on("GET", "/www.googleapis.com/drive/v3/files/index", () =>
    new Response("[Music / Investigative]\nOut There - Epidemic Sound.wav\nSource note: First ~20 seconds: Epidemic Sound\n"),
  );
  mock.on("GET", "/www.googleapis.com/drive/v3/files/guide/export", () => new Response("\u{feff}  Hits go on cuts.\n"));
  mock.on("GET", "/www.googleapis.com/drive/v3/files/boom", () => new Response(new Uint8Array([1, 2, 3, 4])));
}

test("the library is read from Drive, with its notes and guide, through one sign-in", async () => {
  driveFolders();
  const before = mock.calls("/oauth2.googleapis.com/token").length;
  const found = new library.Library();
  const listing = await found.list(false);
  expect(listing.guide).toBe("Hits go on cuts.");
  expect(library.listingJson(listing).sounds).toEqual([
    { id: "song", name: "Out There", kind: "music", category: "Investigative", note: "First ~20 seconds", bytes: 2048 },
    { id: "boom", name: "Boom", kind: "sfx", category: "Hits", bytes: 100 },
  ]);
  // Once read, it answers from memory.
  await found.list(false);
  expect(mock.calls("/oauth2.googleapis.com/token").length).toBe(before + 1);
  const token = mock.calls("/oauth2.googleapis.com/token").at(-1)!;
  expect(token.text()).toContain("grant_type=refresh_token");
  const listed = mock.calls("/www.googleapis.com/drive/v3/files").at(-1)!;
  expect(listed.headers.get("authorization")).toBe("Bearer mock-access-token");
});

test("a sign-in that's missing or refused says so", async () => {
  const restoreEnv = mock.useEnv({ GOOGLE_DOCS_REFRESH_TOKEN: "" });
  try {
    await expect(new library.Library().accessToken()).rejects.toThrow("need you signed in to Edit");
  } finally {
    restoreEnv();
  }
  mock.on("POST", "/oauth2.googleapis.com/token", () => Response.json({ error: "invalid_grant" }, { status: 400 }), 1);
  await expect(new library.Library().accessToken()).rejects.toThrow("Google refused the Drive sign-in (400).");
});

test("curl answers with the status and body, and a Drive refusal is worded for the library", async () => {
  mock.on("GET", "/www.googleapis.com/drive/v3/files/nope", () => Response.json({ error: { message: "File not found" } }, { status: 404 }));
  const [code, body] = await curl("", ["--max-time", "5", "https://www.googleapis.com/drive/v3/files/nope"]);
  expect(code).toBe(404);
  expect(new TextDecoder().decode(body)).toContain("File not found");
  expect(library.driveError(403, '{"error":{"message":"no"}}')).toBe("Google Drive refused the sound library (403): no");
  expect(library.driveError(404, "")).toBe("Google Drive can't find the sound library folder (or that file).");
});

test("a library sound is measured locally even when the project switches to a cloud preview during import", async () => {
  driveFolders();
  const { app, cleanup, native, home } = fixtureHome("library-local");
  try {
    const project = app.store.create("p", { width: 1920, height: 1080, fps: 30 }).project.id;
    native.probe = async () => ({ kind: "audio", duration: 1.5, width: 0, height: 0, fps: 0, has_audio: true });
    native.loudestMoment = async () => {
      await app.store.update(project, "cloud", (p) => { p.media[0]!.path = "http://127.0.0.1:7710/api/cloud/preview?key=boom"; });
      return 0.25;
    };
    let measured = "";
    native.loudnessSpans = async (path, spans) => {
      measured = path;
      return spans.map(() => ({ integrated: -30, loudest: -18, peak: -6 }));
    };
    const reply = await dispatch(app, { id: 1, method: "tools/call", params: { name: "add_from_library", arguments: { id: "boom", times: [2], loudness: -20 } } }, null) as { result: { isError: boolean } };
    expect(reply.result.isError).toBe(false);
    expect(app.store.get(project)!.project.media[0]!.path).toContain("/api/cloud/preview");
    expect(measured).toBe(`${home}/library/sfx/001122334455/Boom.wav`);
  } finally {
    cleanup();
  }
});

test("add_from_library downloads once, marks a short effect's hit and places it at its loudness", async () => {
  driveFolders();
  const { app, cleanup, native, home } = fixtureHome("library-add");
  try {
    native.loudestMoment = async () => 0.25;
    native.loudnessSpans = async (_path, spans) => spans.map(() => ({ integrated: -30, loudest: -18, peak: -6 }));
    // The stub's probe asks ffprobe, which can't read four bytes: the sound probes as a short WAV here.
    native.probe = async () => ({ kind: "audio", duration: 1.5, width: 0, height: 0, fps: 0, has_audio: true });
    const project = app.store.create("p", { width: 1920, height: 1080, fps: 30 }).project.id;
    const reply = (await dispatch(
      app,
      { id: 1, method: "tools/call", params: { name: "add_from_library", arguments: { id: "boom", times: [2], loudness: -20 } } },
      null,
    )) as { result: { content: { text: string }[]; isError: boolean } };
    expect(reply.result.isError).toBe(false);
    expect(reply.result.content[0]!.text).toBe(
      "placed Boom at 2.00s (replacing 0 already near those times); it measures -18.0 LUFS, so volume -2.0 dB puts it at -20.0 LUFS",
    );
    const saved = app.store.get(project)!.project;
    const media = saved.media[0]!;
    expect(media.path).toBe(`${home}/library/sfx/001122334455/Boom.wav`);
    expect(media.markers?.[0]?.name).toBe("hit");
    expect(media.markers?.[0]?.time).toBe(0.25);
    const clip = saved.clips.find((item) => item.type === "audio") as AudioClip;
    expect(clip.volume_db).toBe(-2);
    // Its hit (0.25 s in) on 2 s, playing from just before it (0.1 s), not the file's quiet start.
    expect(clip.start).toBe(Math.round((2 - 0.1) * 30));
    expect(clip.source_in).toBeCloseTo(0.15);
    const downloads = mock.calls("/www.googleapis.com/drive/v3/files/boom").length;
    await library.importSound(app, project, "boom", "agent");
    expect(mock.calls("/www.googleapis.com/drive/v3/files/boom").length).toBe(downloads);
    const missing = (await dispatch(
      app,
      { id: 2, method: "tools/call", params: { name: "add_from_library", arguments: { id: "gone", times: [1] } } },
      null,
    )) as { result: { content: { text: string }[]; isError: boolean } };
    expect(missing.result.content[0]!.text).toBe("no sound gone in the library; list_library shows what's there");
  } finally {
    cleanup();
  }
});

test("list_library lists by kind and category with notes and the guide", async () => {
  driveFolders();
  const { app, cleanup } = fixtureHome("library-list");
  try {
    app.store.create("p", { width: 1920, height: 1080, fps: 30 });
    const reply = (await dispatch(app, { id: 1, method: "tools/call", params: { name: "list_library", arguments: {} } }, null)) as {
      result: { content: { text: string }[] };
    };
    expect(reply.result.content[0]!.text).toBe(
      "The team's sound library (Google Drive). Place one with add_from_library {id}.\n\nMusic / Investigative:\n- song | Out There — First ~20 seconds\n\nSound effects / Hits:\n- boom | Boom\n\nUsage guide (from the library's Doc):\nHits go on cuts.\n",
    );
  } finally {
    cleanup();
  }
});

/** A project with footage sound on A1 (10 s from 2 s in) and music on A2 (muted track ignored). */
async function withSound(app: import("../src/app.ts").App, dir: string): Promise<string> {
  const live = app.store.create("p", { width: 1920, height: 1080, fps: 30 });
  const project = structuredClone(live.project) as Project;
  project.media = [
    { id: "m1", name: "bodycam", path: `${dir}/bodycam.mp4`, kind: "video", duration: 60, width: 1920, height: 1080, fps: 30, has_audio: true },
    { id: "m2", name: "song", path: `${dir}/song.wav`, kind: "audio", duration: 60, width: 0, height: 0, fps: 0, has_audio: true },
  ];
  const audio = (id: string, track: string, media: string, start: number, volume: number): AudioClip => ({
    id,
    track,
    start,
    duration: 300,
    color: "green",
    fade_in: 0,
    fade_out: 0,
    type: "audio",
    media,
    source_in: 2,
    speed: 1,
    volume_db: volume,
  });
  const [a1, a2] = project.tracks.filter((track) => track.kind === "audio").map((track) => track.id);
  project.clips = [audio("c1", a1!, "m1", 0, -3.2), audio("c2", a2!, "m2", 30, 0)];
  await app.store.replace(project.id, null, project, "test");
  return project.id;
}

test("measure_audio and set_loudness read the files' analysis as heard", async () => {
  const { app, cleanup, native, dir } = fixtureHome("library-measure");
  // Neither clip is a voice-over (voiceover.isVoiceover says so itself).
  try {
    const asked: [string, number, number][] = [];
    native.loudnessSpans = async (path, spans) =>
      spans.map((span) => {
        asked.push([path, span.from, span.seconds]);
        return path.endsWith(".mp4") ? { integrated: -24, loudest: -15, peak: -4 } : { integrated: -14, loudest: -8, peak: -0.5 };
      });
    const id = await withSound(app, dir);
    const call = async (name: string, args: Record<string, unknown>) =>
      ((await dispatch(app, { id: 1, method: "tools/call", params: { name, arguments: args } }, null)) as {
        result: { content: { text: string }[]; isError: boolean };
      }).result;
    const measured = await call("measure_audio", {});
    expect(measured.content[0]!.text).toBe(
      "c1 A1 0.00–10.00s bodycam: -27.2 LUFS (volume -3.2 dB)\nc2 A2 1.00–11.00s song: -14.0 LUFS (volume +0.0 dB)",
    );
    expect(asked[0]).toEqual([`${dir}/bodycam.mp4`, 2, 10]);
    // The music to the footage's level (its gain held under -1 dBFS peaks).
    const set = await call("set_loudness", { clip_ids: ["c2"] });
    expect(set.content[0]!.text).toBe("set to -27.2 LUFS: c2 volume -13.2 dB");
    const clip = app.store.get(id)!.project.clips.find((item) => item.id === "c2") as AudioClip;
    expect(clip.volume_db).toBeCloseTo(-13.2, 4);
    const refused = await call("set_loudness", { clip_ids: ["nope"], loudness: -20 });
    expect(refused).toEqual({ content: [{ type: "text", text: "no clip nope" } as never], isError: true });
    const bad = await call("measure_audio", { clip_ids: null });
    expect(bad.content[0]!.text).toBe("clip_ids: invalid type: null, expected a sequence");
  } finally {
    cleanup();
  }
});

test("voice_polish sets a clip's voice, by clip, track or every voice-over, and takes it off", async () => {
  const { app, cleanup, dir } = fixtureHome("library-polish");
  try {
    const id = await withSound(app, dir);
    const call = async (name: string, args: Record<string, unknown>) =>
      ((await dispatch(app, { id: 1, method: "tools/call", params: { name, arguments: args } }, null)) as {
        result: { content: { text: string }[]; isError: boolean };
      }).result;
    const voiceOf = (clip: string) => (app.store.get(id)!.project.clips.find((item) => item.id === clip) as AudioClip).voice;
    expect((await call("voice_polish", { clips: ["c2"] })).content[0]!.text).toContain("1 clip(s) polished crisp");
    expect([voiceOf("c1"), voiceOf("c2")]).toEqual([undefined, "crisp"]);
    expect((await call("voice_polish", { track: "A1", preset: "crisp" })).isError).toBe(false);
    expect(voiceOf("c1")).toBe("crisp");
    expect((await call("voice_polish", { clips: ["c1", "c2"], preset: "none" })).content[0]!.text).toBe("2 clip(s) as recorded again: c1, c2");
    expect([voiceOf("c1"), voiceOf("c2")]).toEqual([undefined, undefined]);
    // Neither is a voice-over; a preset it doesn't know; nothing named.
    expect((await call("voice_polish", { all_voiceovers: true })).content[0]!.text).toBe("no voice-over in this edit");
    expect((await call("voice_polish", { clips: ["c1"], preset: "warm" })).content[0]!.text).toBe('preset is "crisp" or "none" ("none" takes it off)');
    expect((await call("voice_polish", {})).content[0]!.text).toBe("give clips, a track or all_voiceovers: true");
    // A voice-over by name: all_voiceovers finds it.
    await app.store.update(id, "test", (project) => {
      project.clips.find((item) => item.id === "c2")!.name = "Voice-over";
    });
    expect((await call("voice_polish", { all_voiceovers: true })).content[0]!.text).toContain(": c2");
    expect(voiceOf("c2")).toBe("crisp");
  } finally {
    cleanup();
  }
});

test("a sound with no speech to match under says how to ask instead", async () => {
  driveFolders();
  const { app, cleanup, native } = fixtureHome("library-under");
  try {
    native.loudestMoment = async () => 0.25;
    native.probe = async () => ({ kind: "audio", duration: 1.5, width: 0, height: 0, fps: 0, has_audio: true });
    app.store.create("p", { width: 1920, height: 1080, fps: 30 });
    const reply = (await dispatch(
      app,
      { id: 1, method: "tools/call", params: { name: "add_from_library", arguments: { id: "boom", times: [1], under_speech: 6 } } },
      null,
    )) as { result: { content: { text: string }[]; isError: boolean } };
    expect(reply.result.isError).toBe(true);
    expect(reply.result.content[0]!.text).toBe(
      "under_speech needs the edit's speech to measure (no footage sound or voice-over on the timeline to match); give loudness in LUFS instead",
    );
  } finally {
    cleanup();
  }
});

test("safe names keep files on every disk", () => {
  expect(library.safeName("a/b:c.wav")).toBe("a_b_c.wav");
  expect(library.safeName("  ..hidden.wav ")).toBe("hidden.wav");
  expect(library.safeName("...")).toBe("sound.wav");
});

test("without a Google sign-in of its own, Edit asks Google's API through the relay with the person's own sign-in; the team's token never comes down (Nov 4)", async () => {
  const put = mock.useEnv({ GOOGLE_DRIVE_CLIENT_ID: undefined, GOOGLE_DRIVE_CLIENT_SECRET: undefined, GOOGLE_DOCS_REFRESH_TOKEN: undefined, EDIT_GOOGLE_API_URL: undefined });
  try {
    await expect(new library.Library().accessToken()).rejects.toThrow("signed in to Edit");
    const back = mock.useEnv({ EDIT_GOOGLE_API_URL: undefined, EDIT_RELAY_TOKEN: "person-tok" });
    try {
      const signedIn = new library.Library();
      expect(await signedIn.accessToken()).toBe("person-tok");
      // Google's API goes to the relay's gateway; a Doc's public export and other hosts don't.
      expect(google("https://www.googleapis.com/drive/v3/files?q=x")).toBe(`${mock.url}/v1/google/www.googleapis.com/drive/v3/files?q=x`);
      expect(google("https://docs.google.com/document/d/x/export?format=html")).toBe("https://docs.google.com/document/d/x/export?format=html");
      mock.on("GET", "/v1/google/www.googleapis.com/drive/v3/files", () => Response.json({ files: [] }));
      const [code] = await curl(`header = ${quote(`Authorization: Bearer ${await signedIn.accessToken()}`)}\n`, ["--max-time", "10", "https://www.googleapis.com/drive/v3/files?q=x"]);
      expect(code).toBe(200);
      const asked = mock.calls("/v1/google/www.googleapis.com/drive/v3/files", "GET");
      expect(asked.length).toBe(1);
      expect(asked[0]!.headers.get("authorization")).toBe("Bearer person-tok");
      expect(mock.calls("/v1/cloud/google/token", "POST").length).toBe(0);
    } finally {
      back();
    }
  } finally {
    put();
  }
});

test("footage's sound with its music removed is levelled as footage, never called music under the narration", async () => {
  const { app, cleanup, native, dir } = fixtureHome("library-level-cleaned");
  try {
    const fs = await import("node:fs");
    const footageLevels = await import("../src/footage_levels.ts");
    const { cleanedMarker } = await import("../src/music_removed.ts");
    native.loudnessSpans = async (path, spans) => spans.map(() => (path.endsWith("vo.mp3") ? { integrated: -25, loudest: -20, peak: -3 } : { integrated: -38, loudest: -30, peak: -12 }));
    const live = app.store.create("p", { width: 1920, height: 1080, fps: 30 });
    const project = structuredClone(live.project) as Project;
    project.media = [
      { id: "m1", name: "room", path: `${dir}/room.mp4`, kind: "video", duration: 60, width: 640, height: 480, fps: 30, has_audio: true },
      { id: "m2", name: "vo", path: `${dir}/vo.mp3`, kind: "audio", duration: 60, width: 0, height: 0, fps: 0, has_audio: true },
      // A minute long and audio: without its source it would read as a song.
      { id: "m3", name: "room (music removed 1).flac", path: `${dir}/room-clean.flac`, kind: "audio", duration: 60, width: 0, height: 0, fps: 0, has_audio: true, markers: [cleanedMarker({ of: "m1", stretches: [[0, 60]] })] },
    ];
    const transcript = app.media.paths(`${dir}/room.mp4`).transcript;
    fs.mkdirSync(transcript.slice(0, transcript.lastIndexOf("/")), { recursive: true });
    fs.writeFileSync(transcript, JSON.stringify({ model: "test", words: [{ text: "Hi", start: 2.5, end: 3 }, { text: "there", start: 8, end: 9.5 }] }));
    const audio = (id: string, track: string, media: string, start: number, sourceIn: number, name?: string): AudioClip => ({
      id, track, start, duration: 300, color: "green", fade_in: 0, fade_out: 0, type: "audio", media, source_in: sourceIn, speed: 1, volume_db: 0,
      ...(name === undefined ? {} : { name }),
    });
    const [a1, a2] = project.tracks.filter((track) => track.kind === "audio").map((track) => track.id);
    // The cleaned footage under the narration for its whole 10 s.
    project.clips = [audio("c1", a1!, "m3", 0, 2), audio("c2", a2!, "m2", 0, 0, "Voice-over")];
    (project.clips[1] as AudioClip).volume_db = 3;
    await app.store.replace(project.id, null, project, "test");
    footageLevels.issues(app, app.store.get(project.id)!.project);
    await new Promise((resolve) => setTimeout(resolve, 20));
    const found = footageLevels.issues(app, app.store.get(project.id)!.project).issues as { kind: string; first?: string }[];
    expect(found.map((one) => one.kind)).toEqual(["footage_quiet"]);
    expect(found[0]!.first).toBe("c1");
  } finally {
    cleanup();
  }
});

test("level_footage brings the footage's speech to the voice-overs, and the audit says when it's far off", async () => {
  const { app, cleanup, native, dir } = fixtureHome("library-level-footage");
  try {
    const fs = await import("node:fs");
    const footageLevels = await import("../src/footage_levels.ts");
    // The room is quiet (-38 LUFS where people talk), the narration -22; from 20 s in, the room's own file is silent.
    native.loudnessSpans = async (path, spans) =>
      spans.map((span) => (path.endsWith("vo.mp3") ? { integrated: -25, loudest: -20, peak: -3 } : { integrated: span.from >= 20 ? -80 : -38, loudest: -30, peak: -12 }));
    const live = app.store.create("p", { width: 1920, height: 1080, fps: 30 });
    const project = structuredClone(live.project) as Project;
    project.media = [
      { id: "m1", name: "room", path: `${dir}/room.mp4`, kind: "video", duration: 60, width: 640, height: 480, fps: 30, has_audio: true },
      { id: "m2", name: "vo", path: `${dir}/vo.mp3`, kind: "audio", duration: 60, width: 0, height: 0, fps: 0, has_audio: true },
    ];
    const transcript = app.media.paths(`${dir}/room.mp4`).transcript;
    fs.mkdirSync(transcript.slice(0, transcript.lastIndexOf("/")), { recursive: true });
    fs.writeFileSync(transcript, JSON.stringify({ model: "test", words: [{ text: "Hi", start: 2.5, end: 3 }, { text: "there", start: 8, end: 9.5 }] }));
    const audio = (id: string, track: string, media: string, start: number, sourceIn: number, name?: string): AudioClip => ({
      id, track, start, duration: 300, color: "green", fade_in: 0, fade_out: 0, type: "audio", media, source_in: sourceIn, speed: 1, volume_db: 0,
      ...(name === undefined ? {} : { name }),
    });
    const [a1, a2] = project.tracks.filter((track) => track.kind === "audio").map((track) => track.id);
    // c1 says something (2.5–9.5 s of the file), c3 nothing (20–30 s), and the voice-over is 3 dB up (-22 as heard).
    project.clips = [audio("c1", a1!, "m1", 0, 2), audio("c2", a2!, "m2", 300, 0, "Voice-over"), audio("c3", a1!, "m1", 600, 20)];
    (project.clips[1] as AudioClip).volume_db = 3;
    await app.store.replace(project.id, null, project, "test");
    // The first look measures in the background; the next says the footage is 16 LU under.
    expect(footageLevels.issues(app, app.store.get(project.id)!.project).pending).toBe(2);
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(footageLevels.issues(app, app.store.get(project.id)!.project).issues).toEqual([
      { kind: "footage_quiet", clips: 1, seconds: 10, typical_lu_from_voiceover: -16, first: "c1", fix: "level_footage" },
    ]);
    project.clips.push(audio("c4", a1!, "m1", 900, 2), audio("c5", a1!, "m1", 1200, 2));
    await app.store.replace(project.id, null, project, "test");
    const quiet = footageLevels.issues(app, app.store.get(project.id)!.project).issues;
    expect(quiet).toEqual([{ kind: "footage_quiet", clips: 3, seconds: 30, typical_lu_from_voiceover: -16, first: "c1", fix: "level_footage" }]);
    const reply = (await dispatch(app, { id: 1, method: "tools/call", params: { name: "level_footage", arguments: {} } }, null)) as {
      result: { content: { text: string }[] };
    };
    expect(reply.result.content[0]!.text).toBe(
      "footage speech to -22.0 LUFS:\nc1 -38.0 LUFS → +16.0 dB\nc3 nothing said: +16.0 dB\nc4 -38.0 LUFS → +16.0 dB\nc5 -38.0 LUFS → +16.0 dB",
    );
    const levelled = app.store.get(project.id)!.project;
    expect((levelled.clips.find((clip) => clip.id === "c3") as AudioClip).volume_db).toBeCloseTo(16, 4);
    expect(footageLevels.issues(app, levelled).issues).toEqual([]);
  } finally {
    cleanup();
  }
});
