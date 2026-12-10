// captions.ts's tests, and the package's tools and routes end to
// end on the stub (Luna through a stand-in Agents).

import { expect, test } from "bun:test";

import type { App } from "../src/app.ts";
import {
  adjusted,
  anchor,
  CAPTION_BOTTOM,
  captionSize,
  captionStyle,
  cap,
  carried,
  followedGlimpses,
  followedThrough,
  followSpeaker,
  glimpses,
  holdSpeakerFlips,
  joinStrays,
  layOut,
  linesOf,
  lineText,
  named,
  relabels,
  sameSpeaker,
  starredText,
  subtitleName,
  subtitleStyle,
  throwaway,
  uncrammed,
  type Adjusted,
  type Glimpse,
  type Line,
  spelledAsTheCase,
} from "../src/captions.ts";
import { routes } from "../src/captions_tools.ts";
import { clipFrom } from "../src/clips.ts";
import { baseRouter, respond } from "../src/http/server.ts";
import { dispatch } from "../src/mcp/index.ts";
import type { Clip, Media, Project, Rgba, TextClip, TextStyle, Transform } from "../src/model.ts";
import { addTrack, newProject } from "../src/project.ts";
import { f32 } from "../src/rust.ts";
import { findAddon, wrap, type Native } from "../src/native/index.ts";
import * as seams from "../src/seams.ts";
import type { Face, Found } from "../src/seams.ts";
import { serialize, type Transcript, type Word } from "../src/transcribe.ts";
import { fixtureHome, write } from "./helpers/home.ts";

function word(text: string, start: number, end: number, speaker: string): Word {
  return { text, start, end, speaker };
}

test("speakers_match_without_their_brackets", () => {
  expect(sameSpeaker("Pearl", "Pearl (Pearl)")).toBe(true);
  expect(sameSpeaker("Officer Rodriguez", "Rodriguez (Officer Rodriguez)")).toBe(true);
  expect(sameSpeaker("rodriguez", "Rodriguez (Officer Rodriguez)")).toBe(true);
  expect(sameSpeaker("speaker_2", "speaker_2")).toBe(true);
  expect(sameSpeaker("Latricia", "Pearl (Pearl)")).toBe(false);
  expect(sameSpeaker("other", "Pearl (Pearl)")).toBe(false);
  expect(sameSpeaker("", "Pearl (Pearl)")).toBe(false);
});

test("splits_lines_at_pauses_voices_and_sentences", () => {
  const words = [
    word("A", 1.0, 1.1, "s0"),
    word("little", 1.15, 1.4, "s0"),
    word("accident,", 1.45, 1.9, "s0"),
    word("perhaps?", 2.0, 2.5, "s0"),
    word("I", 3.2, 3.3, "s1"),
    word("have", 3.35, 3.5, "s1"),
    word("no", 3.55, 3.7, "s1"),
    word("idea.", 3.75, 4.1, "s1"),
    word("None.", 4.15, 4.5, "s1"),
  ];
  expect(linesOf("c1", words).map(lineText)).toEqual(["A little accident, perhaps?", "I have no idea.", "None."]);
});

test("a_lone_word_said_straight_after_its_speakers_line_joins_it", () => {
  // The Cop teaser: nine words then "down", then the reporter. On its own,
  // squeezed by her line, "down" was left out.
  const said = ["I", "can", "see", "is", "his", "arm", "coming", "up", "and", "down"].map((text, i) => word(text, 8.0 + i * 0.2, 8.15 + i * 0.2, "s1"));
  const words = [...said, word("that's", 10.1, 10.3, "s0"), word("the", 10.3, 10.4, "s0"), word("voice", 10.4, 10.7, "s0")];
  expect(joinStrays(linesOf("c1", words)).map(lineText)).toEqual(["I can see is his arm coming up and down", "that's the voice"]);
  // Not after a pause.
  const later = [...said.slice(0, 9), word("down", 10.6, 10.8, "s1")];
  expect(joinStrays(linesOf("c1", later)).length).toBe(2);
});

test("drops_lines_that_are_only_fillers", () => {
  const line = (words: string[]): Line => ({
    clip: "c1",
    words: words.map((text) => word(text, 0.0, 0.1, "s0")),
    voice: null,
    name: null,
    color: null,
    role: "other",
  });
  expect(throwaway(line(["like"]))).toBe(true);
  expect(throwaway(line(["Um,", "like..."]))).toBe(true);
  expect(throwaway(line(["No."]))).toBe(false);
  expect(throwaway(line(["Like", "this."]))).toBe(false);
});

test("sits_above_or_below_the_face_and_on_screen", () => {
  const frame: [number, number] = [1920.0, 1080.0];
  // A face high in the frame: no room above, so below it.
  expect(anchor([-500.0, -100.0, -300.0, 100.0], "below", [400.0, 80.0], frame, 14.0)).toEqual([0.0, -300.0 + 14.0 + 40.0]);
  // Room above: sits over the head.
  expect(anchor([0.0, -100.0, 200.0, 100.0], "above", [400.0, 80.0], frame, 14.0)[1]).toBe(-14.0 - 40.0);
  // Never off the edge.
  const [x] = anchor([0.0, 900.0, 200.0, 960.0], "above", [400.0, 80.0], frame, 14.0);
  expect(x + 200.0).toBeLessThanOrEqual(960.0);
});

function glimpse(frame: number, faces: Face[], speaker: Face | null): Glimpse {
  return { frame, faces, speaker };
}

test("a_caption_sits_under_a_clear_speaker_and_never_on_a_face", () => {
  const frame: [number, number] = [1920.0, 1080.0];
  const style = captionStyle(1920, 1080);
  // The speaker mid-frame, steady, someone else in shot: under their chin, still, off their face.
  const face: Face = [-100.0, -300.0, 100.0, -60.0];
  const beside: Face = [600.0, -300.0, 760.0, -80.0];
  // Alone on screen: bottom middle, never moving (the user, Oct 29).
  const alone = Array.from({ length: 6 }, (_, i) => glimpse(i * 15.0, [face], face));
  expect(layOut("told me that,", style, frame, alone, true)).toMatchObject({ under_face: false, keys: null, x: 0.0, y: f32(CAPTION_BOTTOM * 1080.0) });
  const seen = Array.from({ length: 6 }, (_, i) => glimpse(i * 15.0, [face, beside], face));
  let laid = layOut("told me that,", style, frame, seen, true);
  expect(laid.under_face).toBe(true);
  // A face that hardly moves: no jitter.
  expect(laid.keys).toBeNull();
  const [w, h] = captionSize("told me that,", style);
  const top = laid.y - h / 2.0;
  expect(top).toBeGreaterThan(seams.faces.grown(face)[3]);
  expect(Math.abs(laid.x) < 1.0 && w > 0.0).toBe(true);
  // Not clearly visible (or the wrong person): bottom middle.
  laid = layOut("told me that,", style, frame, seen, false);
  expect(laid.under_face).toBe(false);
  expect([laid.x, laid.y]).toEqual([0.0, f32(CAPTION_BOTTOM * 1080.0)]);
  // Under the speaker would sit on someone else's face: bottom middle, still off it.
  const other: Face = [-150.0, 0.0, 150.0, 200.0];
  const crowded = Array.from({ length: 6 }, (_, i) => glimpse(i * 15.0, [face, other], face));
  expect(layOut("told me that,", style, frame, crowded, true).under_face).toBe(false);
  // Asked for (a point or a side the agent gave, #30): under them alone on screen, and over someone else's face when nothing else fits.
  expect(layOut("told me that,", style, frame, alone, true, true)).toMatchObject({ under_face: true, keys: null });
  expect(layOut("told me that,", style, frame, crowded, true, true).under_face).toBe(true);
  // A face at the bottom middle moves the fallback aside.
  const low: Face = [-120.0, 250.0, 120.0, 520.0];
  const text = "in that moment, but if I lose my baby";
  laid = layOut(text, style, frame, [glimpse(0.0, [low], null)], false);
  const [lw, lh] = captionSize(text, style);
  const area: Face = [f32(laid.x - lw / 2.0), f32(laid.y - lh / 2.0), f32(laid.x + lw / 2.0), f32(laid.y + lh / 2.0)];
  expect(seams.faces.overlap(area, seams.faces.grown(low))).toBe(0.0);
});

test("a_moving_speaker_is_followed_smoothly", () => {
  const frame: [number, number] = [1920.0, 1080.0];
  const style = captionStyle(1920, 1080);
  const seen = Array.from({ length: 8 }, (_, i) => {
    const x = f32(-400.0 + 60.0 * i + (i % 2 === 0 ? 8.0 : -8.0));
    const face: Face = [x, -300.0, f32(x + 180.0), -80.0];
    return glimpse(i * 15.0, [face, [-900.0, -300.0, -760.0, -80.0]], face);
  });
  const laid = layOut("saying", style, frame, seen, true);
  expect(laid.keys).not.toBeNull();
  const [xs] = laid.keys!;
  // Smoothed: each step forward, no back-and-forth jitter.
  for (let i = 1; i < xs.length; i++) expect(xs[i]!.value).toBeGreaterThanOrEqual(xs[i - 1]!.value - 0.5);
});


test("a_mid-speech_diarisation_flip_keeps_the_scenes_speaker_and_colour", () => {
  const said = (text: string, start: number, end: number, voice: string, name: string, color: string): Line => ({
    clip: "f",
    words: [{ text, start, end, speaker: voice }],
    voice,
    name,
    color,
    role: "witness",
  });
  const lines = [
    said("Listen to me", 1.0, 1.4, "a", "Jane", "#111111"),
    said("because this", 1.45, 1.9, "b", "Officer", "#222222"),
    said("matters now", 1.95, 2.4, "a", "Jane", "#111111"),
  ];
  expect(holdSpeakerFlips(lines)).toBe(1);
  expect(lines[1]).toMatchObject({ voice: "a", name: "Jane", color: "#111111" });

  // A pause for an answer is evidence of a real speaker change, however short the answer is.
  const answer = [
    said("Stop moving now.", 1.0, 2.0, "a", "Officer", "#222222"),
    said("Okay.", 3.0, 3.3, "b", "Jane", "#111111"),
    said("Turn around.", 4.0, 4.5, "a", "Officer", "#222222"),
  ];
  expect(holdSpeakerFlips(answer)).toBe(0);
  expect(answer[1]!.voice).toBe("b");
});

test("glimpses_put_faces_through_the_footages_transform_at_each_frame", () => {
  const face: Face = [0.45, 0.45, 0.55, 0.55];
  const found = new Map<number, Face[]>([
    [0, [face]],
    [1, [face]],
  ]);
  const fitting = (seconds: number): Transform => ({ x: seconds === 0 ? 0 : 100, y: 0, scale: seconds === 0 ? 1 : 2, rotation: 0 });
  const out = glimpses(found, [0, 1], [], [1000, 1000], fitting, [1000, 1000], (seconds) => seconds * 30);
  expect(out).toHaveLength(2);
  const width = (box: Face) => box[2] - box[0];
  expect(width(out[1]!.faces[0]!)).toBeCloseTo(width(out[0]!.faces[0]!) * 2, 3);
  const centre = (box: Face) => (box[0] + box[2]) / 2;
  expect(centre(out[1]!.faces[0]!) - centre(out[0]!.faces[0]!)).toBeCloseTo(100, 3);
});

test("a_followed_captions_keyframes_stay_inside_the_safe_area", () => {
  const frame: [number, number] = [1920.0, 1080.0];
  const style = captionStyle(1920, 1080);
  const other: Face = [-900.0, -300.0, -760.0, -80.0];
  const seen = Array.from({ length: 5 }, (_, i) => {
    const x = 200 + i * 150;
    const face: Face = [x, -300.0, x + 180.0, -80.0];
    return glimpse(i * 15.0, [face, other], face);
  });
  const laid = layOut("a line that follows someone near the edge", style, frame, seen, true);
  expect(laid.keys).not.toBeNull();
  const width = laid.max_width;
  const margin = frame[1] * 0.04;
  for (const key of laid.keys![0]) {
    expect(key.value + width / 2).toBeLessThanOrEqual(frame[0] / 2 - margin + 0.001);
    expect(key.value - width / 2).toBeGreaterThanOrEqual(-frame[0] / 2 + margin - 0.001);
  }
});

test("stretched_words_end_when_they_could_be_said", () => {
  // "right." stretched over 9 s of silence: capped, the pause splits the line.
  const words = [word("All", 0.0, 0.2, "s0"), word("right.", 0.25, 9.4, "s0"), word("Anything", 9.5, 9.7, "s0"), word("else?", 9.75, 10.0, "s0")];
  expect(linesOf("c1", words).length).toBe(1);
  const capped = words.map(cap);
  expect(Math.abs(capped[1]!.end - 1.35)).toBeLessThan(1e-9);
  expect(linesOf("c1", capped).map(lineText)).toEqual(["All right.", "Anything else?"]);
  // Numbers keep their time.
  expect(cap(word("$8,320", 0.0, 3.0, "s0")).end).toBe(3.0);
});

test("crammed_lines_get_time_to_be_read", () => {
  const spans: [number, number][] = [
    [234_750.0, 236_000.0],
    [244_380.0, 244_790.0],
  ];
  // After a word stretched over the gap: read time taken from the gap; it still ends with its words.
  let out = uncrammed(spans, ["All right.", "Anything in your pocket?"], [false, true]);
  expect(out[0]).toEqual(spans[0]!);
  expect(out[1]![1]).toBe(244_790.0);
  expect(Math.abs(out[1]![0] - (244_790.0 - 21.0 * 60.0))).toBeLessThan(1e-6);
  // Nothing stretched before it: up at most LEAD_MS early and held longer.
  out = uncrammed(spans, ["All right.", "Anything in your pocket?"]);
  expect(out[1]![0]).toBe(244_380.0 - seams.subtitles.LEAD_MS);
});

test("narrator_radio_and_background_talk_are_not_subtitled", () => {
  const BACKGROUND = seams.speakers.BACKGROUND;
  const transcript: Transcript = {
    model: "test",
    language: null,
    words: [],
    speakers: { s0: "Officer", s1: "Narrator", s2: "Dispatch" },
    roles: { s0: "officer", s2: "dispatch", [BACKGROUND]: BACKGROUND },
    colors: { s0: "#00e5c7" },
  };
  const words = [
    word("Hands", 0.0, 0.2, "s0"),
    word("up.", 0.25, 0.5, "s0"),
    word("In", 1.0, 1.1, "s1"),
    word("2019,", 1.15, 1.5, "s1"),
    word("Unit", 2.0, 2.2, "s2"),
    word("four.", 2.25, 2.5, "s2"),
    word("Ma'am,", 3.0, 3.2, BACKGROUND),
  ];
  const lines = linesOf("c1", words).map((line) => named(line, transcript));
  expect(lines.filter((line) => !seams.subtitles.hiddenRole(line.role)).map(lineText)).toEqual(["Hands up."]);
  // The narrator read from its name, with no role given.
  expect(lines[1]!.role).toBe("narrator");
  expect(lines[0]!.color).toBe("#00e5c7");
});

test("stars_house_words_in_the_line_they_are_said_in", () => {
  const line: Line = {
    clip: "a1",
    words: [word("What", 10.0, 10.2, "s0"), word("the", 10.25, 10.4, "s0"), word("fuck.", 10.45, 10.7, "s0")],
    voice: "s0",
    name: null,
    color: null,
    role: "officer",
  };
  const words = seams.subtitles.timedWords(line.words, 0.0, 100.0);
  const found: Found[] = seams.subtitles
    .suggestions(words, false, 0.0, 100_000.0)
    .map((suggestion) => ({ clip: "a1", timeline_ms: [suggestion.at_ms, suggestion.end_ms], suggestion }));
  expect(starredText(line, found)).toBe("What the f***.");
  // Found in another clip's sound: left alone.
  expect(starredText({ ...line, clip: "a2" }, found)).toBe("What the fuck.");
});

function subtitleClip(start: number, duration: number, transform: Transform, style: TextStyle): TextClip {
  return {
    id: `s${start}`,
    track: "v9",
    start,
    duration,
    color: "cyan",
    name: "Subtitle · Officer",
    fade_in: 0,
    fade_out: 0,
    keyframes: {},
    type: "text",
    text: "Hands up.",
    style,
    transform,
    animation: { preset: "none", duration: 12, stagger: 1.5 },
    opacity: 1.0,
    word_times: [],
  };
}

const ORIGIN: Transform = { x: 0, y: 0, scale: 1, rotation: 0 };

test("a_rerun_keeps_who_is_who_and_their_colour", () => {
  const labelled = (text: string, colour: Rgba): TextStyle => ({ ...subtitleStyle(1920, 1080), label: { text, color: colour, size: 26.0 } });
  const red: Rgba = [1.0, f32(0.3), f32(0.35), 1.0];
  const project = newProject("p", "t", { width: 1920, height: 1080, fps: 30 });
  // "Officer" was renamed Sinclair on two lines of three; one slipped.
  project.clips = [
    subtitleClip(0, 10, ORIGIN, labelled("Sinclair:", red)),
    subtitleClip(20, 10, ORIGIN, labelled("Sinclair:", red)),
    subtitleClip(40, 10, ORIGIN, labelled("Officer:", [1, 1, 1, 1])),
  ];
  const kept = relabels(project);
  expect(kept.get("Officer")).toEqual(["Sinclair:", red]);
  expect(kept.size).toBe(1);
});

test("the in-video look: white Gabarito with a soft shadow falling down, no box, label or glow", () => {
  const style = subtitleStyle(1920, 1080, "in_video");
  expect(style).toMatchObject({ font: "Gabarito", weight: 700, size: 56, color: [1, 1, 1, 1], max_width: 1536, glow: { enabled: false } });
  expect(style.background ?? null).toBeNull();
  expect(style.label ?? null).toBeNull();
  expect(style.shadow).toMatchObject({ angle: 180, opacity: f32(0.85), distance: 5, blur: 9 });
  // At 4K, as big against the frame.
  expect(subtitleStyle(3840, 2160, "in_video").size).toBe(112);
  // Any other look is the house's.
  expect(subtitleStyle(1920, 1080, "house")).toEqual(subtitleStyle(1920, 1080));
});

test("edit_subtitles_use_first_names_without_glow", () => {
  expect(subtitleStyle(1920, 1080).glow.enabled).toBe(false);
  expect(subtitleName("Jane Doe (Mother)")).toBe("Jane");
  expect(subtitleName("Hayven:")).toBe("Hayven");
  expect(subtitleName("Officer Diaz")).toBe("Diaz");
  expect(subtitleName("Deputy 2")).toBe("Deputy 2");
  expect(subtitleName("Child 2")).toBe("Child 2");
  expect(subtitleName("Sister 3")).toBe("Sister 3");
  expect(subtitleName("")).toBe("Speaker");
  const subtitled = seams.subtitles.houseStyle(1920, 1080, [1, 1, 1, 1]);
  expect(subtitled.glow.enabled).toBe(true);
  expect(subtitled.label).toBeUndefined();
});

test("a_rerun_keeps_subtitles_moved_by_hand", () => {
  const style = subtitleStyle(1920, 1080);
  const placed: Transform = { ...ORIGIN, y: 1080.0 * 0.4 };
  // As add_subtitles left it: nothing to keep.
  expect(adjusted(subtitleClip(0, 30, placed, style), style, placed, [1920, 1080])).toBeNull();
  // Its speaker's label differs per line: not an adjustment.
  const labelled: TextStyle = { ...style, label: { text: "Officer:", color: [1, 1, 1, 1], size: 26.0 } };
  expect(adjusted(subtitleClip(0, 30, placed, labelled), style, placed, [1920, 1080])).toBeNull();
  // Moved up off a blur, and another narrowed.
  const moved: Transform = { ...placed, y: -300.0 };
  const narrow: TextStyle = { ...style, max_width: 700.0, size: 40.0 };
  const old = [subtitleClip(100, 50, moved, style), subtitleClip(150, 50, placed, narrow), subtitleClip(300, 50, placed, style)]
    .map((clip) => adjusted(clip, style, placed, [1920, 1080]))
    .filter((one): one is Adjusted => one !== null);
  expect(old.length).toBe(2);
  // A new line over most of the first takes its place; mostly over the second, its width and size.
  expect(carried(old, 95, 140)?.transform).toEqual(moved);
  const second = carried(old, 140, 190);
  expect(second === null ? null : [second.max_width, second.size]).toEqual([700.0, 40.0]);
  // Over only unadjusted ones, or nothing: the house place.
  expect(carried(old, 300, 350)).toBeNull();
  expect(carried(old, 200, 260)).toBeNull();
});

// ---------------------------------------------------------------------------
// End to end on the stub

function bodycam(dir: string): Media {
  return { id: "m", name: "bodycam", path: `${dir}/bodycam.mp4`, kind: "video", duration: 60, width: 1920, height: 1080, fps: 30, has_audio: true };
}

const TRANSCRIPT: Transcript = {
  model: "scribe_v2",
  language: "eng",
  words: [
    { text: "Stop", start: 1.0, end: 1.3, speaker: "speaker_0" },
    { text: "moving", start: 1.35, end: 1.7, speaker: "speaker_0" },
    { text: "now.", start: 1.75, end: 2.0, speaker: "speaker_0" },
    { text: "Okay.", start: 3.0, end: 3.3, speaker: "speaker_1" },
  ],
  speakers: { speaker_0: "Officer", speaker_1: "Jane (Mother)" },
  roles: { speaker_0: "officer", speaker_1: "witness" },
  colors: { speaker_0: "#00e5c7", speaker_1: "#e57e00" },
};

async function footage(app: App, dir: string): Promise<string> {
  const media = bodycam(dir);
  // A file (empty: FFmpeg can't read it) for the media key to name.
  write(media.path, "");
  write(app.media.paths(media.path).transcript, serialize(TRANSCRIPT));
  const live = app.store.create("p", { width: 1920, height: 1080, fps: 30 });
  const project = structuredClone(live.project) as Project;
  project.media = [media];
  const clips: Clip[] = [
    {
      id: "f",
      track: "v1",
      start: 0,
      duration: 900,
      color: "blue",
      fade_in: 0,
      fade_out: 0,
      type: "video",
      media: "m",
      source_in: 0,
      speed: 1,
      transform: { x: 0, y: 0, scale: 1, rotation: 0 },
      opacity: 1,
      link: "l1",
    },
    { id: "a", track: "a4", start: 0, duration: 900, color: "blue", fade_in: 0, fade_out: 0, type: "audio", media: "m", source_in: 0, speed: 1, volume_db: 0, link: "l1" },
  ];
  project.clips = clips;
  await app.store.replace(project.id, null, project, "test");
  return project.id;
}

async function call(app: App, name: string, args: Record<string, unknown>): Promise<{ text: string; isError: boolean }> {
  const reply = (await dispatch(app, { id: 1, method: "tools/call", params: { name, arguments: args } }, null)) as {
    result: { content: { text: string }[]; isError: boolean };
  };
  return { text: reply.result.content[0]!.text, isError: reply.result.isError };
}

test("caption_speakers asks Claude who speaks and lays the intro's captions out (no faces found: bottom middle)", async () => {
  const { app, dir, store, cleanup } = fixtureHome("captions");
  const { standIn } = await import("../src/ai_claude.ts");
  const was = standIn.post;
  try {
    const id = await footage(app, dir);
    // What Claude is sent (the request's file), and its answer.
    const asked: { messages: { content: unknown }[]; response_format?: unknown }[] = [];
    standIn.post = async (bodyFile) => {
      asked.push(JSON.parse((await import("node:fs")).readFileSync(bodyFile, "utf8")) as (typeof asked)[number]);
      return { choices: [{ message: { content: JSON.stringify({ lines: [{ n: 0, above: true, people: [{ who: "Officer", face: [100, 400, 300, 600] }], overlays: [] }, { n: 1, above: true, people: [], overlays: [] }] }) } }] };
    };
    // The stills are FFmpeg's; there's no footage here, so it says so.
    // The footage on screen with its sound gone (B-roll under a narration): nothing heard, nothing captioned.
    const silent = structuredClone(store.get(id)!.project);
    silent.clips = silent.clips.filter((clip) => clip.type !== "audio");
    await store.replace(id, null, silent, "test");
    let reply = await call(app, "caption_speakers", { project_id: id });
    expect(reply).toEqual({ text: "No speech in that part of the timeline (is the footage transcribed?).", isError: true });
    await store.replace(id, null, { ...silent, clips: structuredClone(store.get(id)!.project.clips).concat([{ id: "a", track: "a4", start: 0, duration: 900, color: "blue", fade_in: 0, fade_out: 0, type: "audio", media: "m", source_in: 0, speed: 1, volume_db: 0, link: "l1" } as never]) }, "test");
    reply = await call(app, "caption_speakers", { project_id: id });
    expect(reply).toEqual({ text: "couldn't take a still", isError: true });
    // A plain subtitle of a line about to be captioned, and one of a line that isn't.
    await store.update(id, "test", (p) => {
      const track = addTrack(p, "video");
      const plain = (cid: string, start: number) =>
        clipFrom({ id: cid, track, start, duration: 40, color: "blue", fade_in: 0, fade_out: 0, type: "text", name: "Subtitle · Officer", text: "Stop moving now.", style: subtitleStyle(1920, 1080), transform: { x: 0, y: 432, scale: 1, rotation: 0 }, opacity: 1 });
      p.clips.push(plain("s1", 30), plain("s2", 300));
    });
    // With stills (an FFmpeg that "takes" them), the captions go in.
    const bin = `${dir}/bin`;
    write(`${bin}/ffmpeg`, "#!/bin/sh\nexit 0\n");
    (await import("node:fs")).chmodSync(`${bin}/ffmpeg`, 0o755);
    const before = process.env.EDIT_FFMPEG;
    process.env.EDIT_FFMPEG = `${bin}/ffmpeg`;
    (await import("../src/tools.ts")).forget();
    try {
      reply = await call(app, "caption_speakers", { project_id: id, start: 0, end: 10 });
    } finally {
      if (before === undefined) delete process.env.EDIT_FFMPEG;
      else process.env.EDIT_FFMPEG = before;
      (await import("../src/tools.ts")).forget();
    }
    expect(reply.isError).toBe(false);
    expect(reply.text.startsWith("captioned 0–10s: {")).toBe(true);
    const summary = JSON.parse(reply.text.slice(reply.text.indexOf("{"))) as Record<string, unknown>;
    expect(summary).toMatchObject({ lines: 2, placed: 2, under_the_speakers_face: 0, bottom_middle: 2, speakers: ["Officer", "Jane (Mother)"], subtitles_removed: 1 });
    // The line captioned isn't shown twice; the other subtitle stays.
    expect(store.get(id)!.project.clips.filter((clip) => clip.id === "s1" || clip.id === "s2").map((clip) => clip.id)).toEqual(["s2"]);
    expect(asked).toHaveLength(1);
    expect(asked[0]!.response_format).toBeDefined();
    const prompt = (asked[0]!.messages[1]!.content as { text?: string }[])[0]!.text!;
    expect(prompt).toContain("Who's who: speaker_0 (Officer); speaker_1 (Jane (Mother)).");
    // A still per short line, numbered, its moment said (Nov 12: a line of 1.5 s or more gets three, from its start, middle and end).
    expect(prompt).toContain("line 0 [1.0s, speaker_0 (Officer)] Stop moving now. (still 0 at 1.5s)\nline 1 [3.0s, speaker_1 (Jane (Mother))] Okay. (still 1 at 3.1s)");
    const captions = store.get(id)!.project.clips.filter((clip): clip is TextClip => clip.type === "text" && (clip.name ?? "").startsWith("Caption"));
    expect(captions.map((clip) => [clip.name, clip.text, clip.start, clip.duration, clip.transform.y, clip.animation.preset])).toEqual([
      ["Caption · Officer", "Stop moving now.", 30, 41, f32(388.8), "words"],
      ["Caption · Jane (Mother)", "Okay.", 90, 20, f32(388.8), "words"],
    ]);
    expect(captions[0]!.style).toMatchObject({ font: "Montserrat", size: 44, max_width: 806 });
    expect(captions[0]!.word_times).toEqual([0, f32(10.5), f32(22.5)]);
    // place_captions lays them out again (no faces analysed under them here).
    const placed = await call(app, "place_captions", { project_id: id, under: { [captions[0]!.id]: "bottom" } });
    expect(placed.isError).toBe(false);
    // The one not named, with no face found by it, keeps its place (#30).
    expect(JSON.parse(placed.text)).toMatchObject({ captions: 1, under_the_speakers_face: 0, bottom_middle: 1, kept_in_place: 1 });
    expect((await call(app, "place_captions", { project_id: id, under: { x: [1] } })).text).toBe("under.x: a point is [x, y]");
    expect((await call(app, "place_captions", { project_id: id, under: { x: 3 } })).text).toBe('under.x: "bottom", "auto", "left", "right" or [x, y]');
    // A point with no face found at it (the back of a head, #30): under that point all the same; the other stays put.
    const caption = (n: number) => store.get(id)!.project.clips.find((clip): clip is TextClip => clip.id === captions[n]!.id)!;
    const other = structuredClone(caption(1).transform);
    const point = JSON.parse((await call(app, "place_captions", { project_id: id, under: { [captions[0]!.id]: [1480, 510] } })).text) as { each: Record<string, unknown>[] };
    expect(point.each).toEqual([
      { clip: captions[0]!.id, text: "Stop moving now.", under_face: true, why: "the point given" },
      { clip: captions[1]!.id, text: "Okay.", kept: true, why: "kept where it was (no footage analysed under it)" },
    ]);
    // Centred under the point (520 px right of the middle, 30 above), its top just below the head around it.
    const { x, y } = caption(0).transform;
    expect(Math.abs(x - 520)).toBeLessThan(1);
    expect(y - captionSize("Stop moving now.", caption(0).style)[1] / 2).toBeGreaterThan(-30 + 0.06 * 1080);
    expect(y).toBeLessThan(250);
    expect(caption(1).transform).toEqual(other);
    // A side: nobody found there, low on that side.
    const side = JSON.parse((await call(app, "place_captions", { project_id: id, under: { [captions[1]!.id]: "left" } })).text) as { each: Record<string, unknown>[] };
    expect(side.each[1]).toEqual({ clip: captions[1]!.id, text: "Okay.", under_face: false, why: "the left side asked for" });
    expect(caption(1).transform.x).toBe(-480);
    expect(caption(0).transform.x).toBe(x);
    // The footage read and nobody in the shot (#101, zegcy 0:14–0:24: captions beside an officer who was off screen):
    // a point, a side or a caption left by itself goes bottom middle, never beside nobody.
    const { native: current, useNative } = await import("../src/native/index.ts");
    const real = current();
    const was = useNative({ ...real, facesDetect: async () => ({}) } as Native);
    try {
      const empty = JSON.parse((await call(app, "place_captions", { project_id: id, under: { [captions[0]!.id]: [1480, 510], [captions[1]!.id]: "left" } })).text) as { each: Record<string, unknown>[] };
      expect(empty.each.map((one) => [one.under_face, one.why])).toEqual([
        [false, "the point given: nobody there in the shot, so bottom middle"],
        [false, "the left side asked for: nobody there in the shot, so bottom middle"],
      ]);
      for (const n of [0, 1]) expect([caption(n).transform.x, caption(n).transform.y]).toEqual([0, f32(388.8)]);
      // Unnamed, sitting beside nobody: bottom middle too (it was only kept where it was with nothing read under it).
      await store.update(id, "test", (p) => {
        const own = p.clips.find((clip): clip is TextClip => clip.id === captions[1]!.id)!;
        own.transform.x = 600;
        own.transform.y = -200;
      });
      const alone = JSON.parse((await call(app, "place_captions", { project_id: id, under: { [captions[0]!.id]: "bottom" } })).text) as { each: Record<string, unknown>[] };
      expect(alone.each[1]).toMatchObject({ under_face: false, why: "no face beside it" });
      expect([caption(1).transform.x, caption(1).transform.y]).toEqual([0, f32(388.8)]);
    } finally {
      useNative(was);
    }
    // The in-video look (Sphe, Nov 18): Gabarito in each speaker's colour, no box, kept on the project for later runs.
    expect((await call(app, "caption_speakers", { project_id: id, look: "boxed" })).text).toContain('look is "house"');
    const colourOf = (who: string) => store.get(id)!.project.clips.find((clip): clip is TextClip => clip.type === "text" && clip.name === `Caption · ${who}`)!.style.color;
    const officer = colourOf("Officer");
    process.env.EDIT_FFMPEG = `${bin}/ffmpeg`;
    (await import("../src/tools.ts")).forget();
    try {
      reply = await call(app, "caption_speakers", { project_id: id, start: 0, end: 10, look: "in_video" });
    } finally {
      if (before === undefined) delete process.env.EDIT_FFMPEG;
      else process.env.EDIT_FFMPEG = before;
      (await import("../src/tools.ts")).forget();
    }
    expect(reply.isError).toBe(false);
    expect(store.get(id)!.project.subtitle_look).toBe("in_video");
    const inVideo = store.get(id)!.project.clips.filter((clip): clip is TextClip => clip.type === "text" && (clip.name ?? "").startsWith("Caption"));
    expect(inVideo).toHaveLength(2);
    expect(inVideo[0]!.style).toMatchObject({ font: "Gabarito", weight: 700, size: 56, glow: { enabled: false } });
    expect(inVideo[0]!.style.background ?? null).toBeNull();
    expect(inVideo[0]!.style.label ?? null).toBeNull();
    expect(inVideo[0]!.style.color).toEqual(officer);
  } finally {
    standIn.post = was;
    cleanup();
  }
});

test("track_region, transcribe, find_in_footage and the routes answer", async () => {
  const { app, dir, cleanup } = fixtureHome("captions-tools");
  try {
    const id = await footage(app, dir);
    expect((await call(app, "track_region", { project_id: id })).text).toBe("time is required");
    expect((await call(app, "track_region", { project_id: id, time: 1 })).text).toBe("follow is required");
    expect((await call(app, "track_region", { project_id: id, time: 1, follow: "x", box: [1, 2] })).text).toBe("box is [x0, y0, x1, y1]");
    expect((await call(app, "track_region", { project_id: id, time: 100, follow: "x", box: [1, 2, 3, 4] })).text).toBe("no footage at that time to track");
    expect((await call(app, "track_region", { project_id: id, time: 1, follow: "x", box: [1, 2, 3, 4] })).text).toBe("no clip x");
    expect((await call(app, "track_region", { project_id: id, time: 1, follow: "a", box: [1, 2, 3, 4], boxes: [{ time: 99, box: [1, 2, 3, 4] }] })).text).toBe(
      "the box at 99.00s isn't on the footage tracked (f plays 0.00–30.00s); give boxes on that clip",
    );
    // A callout's words track the footage under them, never the arrow picture drawn above them (N3on v2's Sky Bri arrow "stays still").
    {
      const project = structuredClone(app.store.get(id)!.project) as Project;
      for (const track of ["v8", "v9"]) if (!project.tracks.some((one) => one.id === track)) project.tracks.push({ id: track, kind: "video" } as Project["tracks"][number]);
      project.clips.push(clipFrom({ id: "t", track: "v8", start: 0, duration: 900, type: "text", text: "SKY BRI" }));
      project.clips.push(clipFrom({ id: "w", track: "v9", start: 0, duration: 900, type: "video", media: "m", name: "Janitor · arrow" }));
      await app.store.replace(id, null, project, "test");
      expect((await call(app, "track_region", { project_id: id, time: 1, follow: "t", box: [1, 2, 3, 4], boxes: [{ time: 99, box: [1, 2, 3, 4] }] })).text).toBe(
        "the box at 99.00s isn't on the footage tracked (f plays 0.00–30.00s); give boxes on that clip",
      );
    }
    expect((await call(app, "transcribe", { project_id: id, media_id: "m" })).text).toBe('transcript for bodycam: "ready", Scribe heard all of it already (scribe_v2); read it with media_transcript (or ask again: true over a range to hear a bad stretch over)');
    expect((await call(app, "transcribe", { project_id: id, media_id: "x" })).text).toBe("no media x");
    const found = await call(app, "find_in_footage", { project_id: id, phrases: ["stop moving"] });
    expect(JSON.parse(found.text)).toEqual({
      results: [{ phrase: "stop moving", hits: [{ media: "m", name: "bodycam", at: 1, end: 1.7, speaker: "Officer", exact: true, said: "Stop moving now. Okay." }] }],
      untranscribed_media: [],
    });
    expect((await call(app, "find_in_footage", { project_id: id, phrases: [] })).text).toBe("give 1 to 60 phrases");
    const one = await call(app, "find_in_footage", { project_id: id, query: "stop moving" });
    expect(JSON.parse(one.text)).toEqual(JSON.parse(found.text));
    expect((await call(app, "find_in_footage", { project_id: id })).text).toBe("give phrases (a list of phrases) or query (one phrase); phrases: invalid type: null, expected a sequence");

    const router = baseRouter();
    routes(router);
    const post = (path: string, body?: unknown) =>
      respond(
        app,
        router,
        new Request(`http://localhost:7700${path}`, {
          method: "POST",
          headers: body === undefined ? { host: "localhost:7700" } : { host: "localhost:7700", "content-type": "application/json" },
          body: body === undefined ? undefined : JSON.stringify(body),
        }),
        null,
      ) as Promise<Response>;
    let response = await post(`/api/projects/${id}/media/m/transcribe`);
    expect([response.status, await response.text()]).toEqual([
      200,
      '{"status":{"light":"pending","peaks":"pending","proxy":"pending","proxy_progress":0,"thumb_count":0,"thumbs":"pending","transcript":"ready"}}',
    ]);
    response = await post(`/api/projects/${id}/media/x/transcribe`);
    expect([response.status, await response.json()]).toEqual([404, { error: "no such media" }]);
    response = await post(`/api/projects/nope/captions`);
    expect([response.status, await response.json()]).toEqual([404, { error: "no such project" }]);
    response = await post(`/api/projects/${id}/captions`, { start: "x" });
    expect(response.status).toBe(422);
    // Claude watches since Oct 30, with no key of Edit's own; the watch goes on (here to the test footage, which can't be cut).
    response = await post(`/api/projects/${id}/watch`, { force: true });
    expect(response.status).toBe(400);
    const said = ((await response.json()) as { error: string }).error;
    expect(said).not.toContain("cloud token");
    expect(said).toContain("couldn't cut the window");
  } finally {
    cleanup();
  }
});

test("subtitles spell the case's names as the case does", () => {
  // "misspelling of name": the transcriber's "Cornelius" for the script's "Corneliuz".
  expect(spelledAsTheCase("I'm at the hospital with Cornelius", ["Corneliuz Shand", "Tabitha Frank"])).toBe("I'm at the hospital with Corneliuz");
  // Words that aren't one letter off, or are names already, stay.
  expect(spelledAsTheCase("Tabitha said Then they left", ["Tabitha Frank", "Thea"])).toBe("Tabitha said Then they left");
  expect(spelledAsTheCase("Officer Sinclair", [])).toBe("Officer Sinclair");
  // #101: "Officer" is one letter off the case's "Office" and was turned into it; ranks and offices are never corrected.
  const czs45 = ["Officer Hale", "Harris County Sheriff's Office", "Corneliuz Shand"];
  expect(spelledAsTheCase("then Officer Hale walks in", czs45)).toBe("then Officer Hale walks in");
  expect(spelledAsTheCase("back at the Sheriff's Office later", czs45)).toBe("back at the Sheriff's Office later");
  expect(spelledAsTheCase("and Office Hale said no", czs45)).toBe("and Officer Hale said no");
  expect(spelledAsTheCase("with Cornelius again", czs45)).toBe("with Corneliuz again");
});


test("a speaker's face is followed frame by frame by the tracker between where they were seen, never jumping between sightings", async () => {
  // Sphe, Nov 12: "do we not have a model go frame by frame and try detect where each person who is speaking is and track it to them?"
  const addon = findAddon();
  if (addon === null) return;
  const { app, store, cleanup } = fixtureHome("captions-follow");
  try {
    (app as unknown as { native: Native }).native = wrap(require(addon) as Native);
    // A "face" (a textured square) moving right at 200 px a second over a textured still background.
    const clip = `${store.cacheDir()}/moving.mp4`;
    const made = Bun.spawnSync(["ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i", "nullsrc=size=640x360:rate=30:duration=3,geq=lum='mod(X*7+Y*13,255)':cb=128:cr=128",
      "-f", "lavfi", "-i", "testsrc=size=60x60:rate=30:duration=3", "-filter_complex", "[0][1]overlay=x='100+200*t':y=150", "-c:v", "libx264", "-pix_fmt", "yuv420p", clip]);
    expect(made.exitCode).toBe(0);
    const media = { id: "m", name: "moving.mp4", path: clip, kind: "video", duration: 3, width: 640, height: 360, fps: 30, has_audio: false } as unknown as Media;
    const boxAt = (t: number): [number, number, number, number] => [(100 + 200 * t) / 640, 150 / 360, (160 + 200 * t) / 640, 210 / 360];
    const followed = await followSpeaker(app, media, 0.2, 2.8, [{ at: 0.5, face: boxAt(0.5) }, { at: 2.5, face: boxAt(2.5) }]);
    expect(followed.length).toBeGreaterThan(60);
    // Where the square really was at every frame followed, to within a few pixels (the sightings were 2 s apart).
    const off = followed.map(([time, face]) => Math.abs(((face[0] + face[2]) / 2) * 640 - (130 + 200 * time)));
    expect(Math.max(...off)).toBeLessThan(12);
    expect(followedThrough(followed, 0.2, 2.8, 30)).toBe(true);
    // Its glimpses, ten a second, carry the speaker's box for the caption's keyframes.
    const seen = followedGlimpses(null, followed, [640, 360], { x: 0, y: 0, scale: 1, rotation: 0 }, [1920, 1080], (seconds) => seconds * 30, 90, 30);
    expect(seen.length).toBeGreaterThan(20);
    expect(seen.every((one) => one.speaker !== null)).toBe(true);
  } finally {
    cleanup();
  }
}, 60_000);
