// edit_review.ts's tests.

import { expect, test } from "bun:test";
import * as fs from "node:fs";

import { calloutTiming, cutMidWord, footageAhead, lineFrames, narrationInFootage, offScript, scriptOrder, spokenWords, subtitleCoverage, textLate, textNotSaid, unsubtitledSpeech, wordFrames } from "../src/edit_review.ts";
import type { AudioClip, Clip, Project, TextClip } from "../src/model.ts";
import { addTrack, newProject } from "../src/project.ts";
import type { Transcript } from "../src/transcribe.ts";

const SETTINGS = { width: 1920, height: 1080, fps: 30 };

function sound(id: string, track: string, media: string, start: number, duration: number, extra: Partial<AudioClip> = {}): AudioClip {
  return { id, track, start, duration, color: "blue", fade_in: 0, fade_out: 0, type: "audio", media, source_in: 0, speed: 1, volume_db: 0, ...extra };
}

function words(id: string, track: string, text: string, start: number, duration: number): TextClip {
  return {
    id,
    track,
    start,
    duration,
    color: "blue",
    fade_in: 0,
    fade_out: 0,
    type: "text",
    text,
    style: { font: "Geist", weight: 700, size: 96, color: [1, 1, 1, 1], tracking: 0, line_height: 1.15, glow: { enabled: true, color: null, radius: 46, strength: 0.5 } },
    transform: { x: 0, y: 0, scale: 1, rotation: 0 },
    animation: { preset: "none", duration: 12, stagger: 1.5 },
    opacity: 1,
  };
}

/** Audits a real project read-only: EDIT_AUDIT_PROJECT=<project.json> EDIT_AUDIT_CACHE=<~/.edit/cache> (the transcripts by media key folder are read as they are). */
test.skipIf(process.env.EDIT_AUDIT_PROJECT === undefined)("audit_a_real_project", () => {
  const project = JSON.parse(fs.readFileSync(process.env.EDIT_AUDIT_PROJECT!, "utf8")) as Project;
  // The censor half is native (edit-engine); this prints the callouts' timing.
  console.log(JSON.stringify(calloutTiming(project, new Map()), null, 2));
});

test("a_callout_after_its_words_were_said_is_flagged", () => {
  const p = newProject("p", "callouts", SETTINGS);
  p.media.push({ id: "vo", name: "voice-over", path: "/vo.mp3", kind: "audio", duration: 30.0, width: 0, height: 0, fps: 0, has_audio: true });
  const said = (list: [string, number][]): Transcript => ({
    model: "test",
    language: null,
    words: list.map(([text, start]) => ({ text, start, end: start + 0.3 })),
    speakers: {},
    roles: {},
    colors: {},
  });
  // "...a floor that looked freshly mopped (4.5 s), all pointed the same way, out the back door."
  let transcripts = new Map([
    [
      "vo",
      said([
        ["floor", 3.3],
        ["freshly", 4.0],
        ["mopped", 4.5],
        ["same", 6.0],
        ["way", 6.3],
        ["back", 7.5],
        ["door.", 7.8],
      ]),
    ],
  ]);
  p.clips.push({ ...sound("voice", "a4", "vo", 0, 600), name: "Voice-over" });
  // Up 1.6 s after "mopped": flagged. A plain caption isn't a quote.
  const late = words("late", "v2", "“Like they mopped or something?”", 185, 78);
  p.clips.push(late);
  p.clips.push(words("label", "v3", "Freshly mopped", 300, 30));
  const issues = calloutTiming(p, transcripts) as { said_at: number }[];
  expect(issues.length).toBe(1);
  expect(issues[0]!.said_at).toBe(140);
  // On the word, it's fine.
  late.start = 130;
  expect(calloutTiming(p, transcripts)).toEqual([]);
  // A quote nobody nearby says (the narration only points to it) is left to judgement.
  late.text = "“I knew her for years”";
  late.start = 400;
  expect(calloutTiming(p, transcripts)).toEqual([]);
  // Said a moment before, but paraphrased under it ("she thought her mother
  // was" under "I think she was pregnant"): where it belongs.
  transcripts = new Map([
    [
      "vo",
      said([
        ["pregnant", 3.7],
        ["until", 4.2],
        ["she", 9.2],
        ["thought", 10.2],
        ["her", 10.4],
        ["mother", 10.5],
        ["was.", 10.8],
      ]),
    ],
  ]);
  late.text = "“I think she\nwas pregnant.”";
  late.start = 210;
  late.duration = 142;
  expect(calloutTiming(p, transcripts)).toEqual([]);
});

test("coverage_reports_missing_speech_and_skips_hidden_roles_and_segments", () => {
  const p = newProject("p", "review", SETTINGS);
  p.media.push({ id: "m", name: "source", path: "/unused", kind: "video", duration: 10.0, width: 1920, height: 1080, fps: 30.0, has_audio: true, markers: [] });
  const a = p.tracks.find((track) => track.kind === "audio")!.id;
  const v = addTrack(p, "video");
  p.tracks.find((track) => track.id === v)!.subtitles = true;
  const clips: Clip[] = [sound("audio", a, "m", 0, 300, { source_in: 2, speed: 0.5 }), words("sub", v, "covered", 0, 60)];
  p.clips = clips;
  const transcript: Transcript = {
    model: "test",
    language: null,
    words: [
      { text: "covered", start: 2.2, end: 2.4 },
      { text: "missing", start: 3.5, end: 3.7 },
      { text: "radio", start: 4.0, end: 4.2, speaker: "radio" },
    ],
    speakers: {},
    roles: { radio: "dispatch" },
    colors: {},
  };
  const transcripts = new Map([["m", transcript]]);
  const review = subtitleCoverage(p, transcripts) as { checked_words: number; uncovered_words: number; examples_seconds: { words: string }[] };
  expect(review.checked_words).toBe(2);
  expect(review.uncovered_words).toBe(1);
  expect(review.examples_seconds[0]!.words).toBe("missing");
  p.segments = [{ start: 60, end: 300, kind: "narration" }];
  expect((subtitleCoverage(p, transcripts) as { uncovered_words: number }).uncovered_words).toBe(0);
});

const bodycam = (words: [string, number, number][]): Transcript => ({
  model: "test",
  language: null,
  words: words.map(([text, start, end]) => ({ text, start, end, speaker: "speaker_0" })),
  speakers: {},
  roles: {},
  colors: {},
});

function footageProject(): Project {
  const p = newProject("p", "footage", SETTINGS);
  p.media.push({ id: "m7", name: "bodycam", path: "/b.mp4", kind: "video", duration: 600.0, width: 1920, height: 1080, fps: 30, has_audio: true });
  const v1 = p.tracks.find((track) => track.kind === "video")!.id;
  const a1 = p.tracks.find((track) => track.kind === "audio")!.id;
  // 272.2–277.2 s of the file, as Mom & Teen's first teaser played it.
  p.clips.push({
    id: "c24", track: v1, start: 0, duration: 150, color: "blue", fade_in: 0, fade_out: 0, type: "video", media: "m7",
    source_in: 272.2, speed: 1, transform: { x: 0, y: 0, scale: 1, rotation: 0 }, opacity: 1,
  } as Clip);
  p.clips.push(sound("c25", a1, "m7", 0, 150, { source_in: 272.2 }));
  return p;
}

const TEASER = bodycam([
  ["Start", 272.38, 272.5], ["us", 272.54, 272.6], ["a", 272.64, 272.66], ["medic", 272.7, 272.88], ["right", 272.92, 273.02],
  ["now", 273.06, 273.12], ["in", 273.14, 273.18], ["the", 273.2, 273.24], ["backyard.", 273.26, 273.62],
  ["Come", 274.0, 274.2], ["on,", 274.25, 274.4], ["baby.", 274.45, 274.8],
  ["Yeah,", 277.2, 277.28], ["there", 277.34, 277.44], ["it", 277.46, 277.52], ["is.", 277.56, 277.74], ["Goddamn", 277.82, 278.2], ["it.", 278.24, 278.36],
]);

test("footage_that_stops_short_of_its_script_range_is_flagged", () => {
  const p = footageProject();
  p.script = {
    source: "doc",
    blocks: [{ kind: "footage", url: "u", file: "f", start: 272, end: 278, label: "4:32-4:38", notes: ["start...it"], media: "m7", words: ["start", "it"], clip: "c24" }],
  } as Project["script"];
  const [issue] = offScript(p, new Map([["m7", TEASER]])) as Record<string, unknown>[];
  expect(issue).toMatchObject({ kind: "off_script", range: "4:32-4:38", clip: "c24" });
  expect(issue!.seconds_not_played).toBeGreaterThan(0.5);
  // Played whole, nothing to say.
  (p.clips[0] as { duration: number }).duration = 190;
  expect(offScript(p, new Map([["m7", TEASER]]))).toEqual([]);
});

test("a_short_range_in_silence_played_whole_is_not_flagged_for_the_clips_that_carry_on_after_it", () => {
  // R3V, Nov 1: "uh-huh… uh-huh" at 23:49–23:50 (nothing the transcriber heard) read as 38.8 s not played.
  const p = footageProject();
  const template = p.clips[0] as Clip;
  p.clips.push({ ...template, id: "r1", start: 600, duration: 30, source_in: 279 } as Clip, { ...template, id: "r2", start: 630, duration: 60, source_in: 285 } as Clip);
  p.script = {
    source: "doc",
    blocks: [{ kind: "footage", url: "u", file: "f", start: 279, end: 280, label: "4:39-4:40", notes: [], media: "m7", words: ["uh-huh", "uh-huh"], clip: "r1" }],
  } as unknown as Project["script"];
  expect(offScript(p, new Map([["m7", TEASER]]))).toEqual([]);
});

test("a_script_range_whose_clip_is_gone_is_flagged_unless_its_footage_plays_elsewhere", () => {
  const p = footageProject();
  p.script = {
    source: "doc",
    blocks: [{ kind: "footage", url: "u", file: "f", start: 272, end: 278, label: "4:32-4:38", notes: ["start...it"], media: "m7", words: ["start", "it"], clip: "gone" }],
  } as Project["script"];
  // Its footage plays whole from another clip: nothing to say.
  (p.clips[0] as { duration: number }).duration = 190;
  expect(offScript(p, new Map([["m7", TEASER]]))).toEqual([]);
  // Cut from the edit altogether, and with no words to find it by.
  p.clips.splice(0, 1);
  delete (p.script!.blocks[0] as { words?: unknown }).words;
  const [issue] = offScript(p, new Map()) as Record<string, unknown>[];
  expect(issue).toMatchObject({ kind: "off_script", range: "4:32-4:38", clip_gone: true });
});

test("a_script_range_played_before_the_one_the_script_has_before_it_is_flagged", () => {
  const p = footageProject();
  p.clips.push({ ...(p.clips[0] as Clip), id: "c26", start: 150, source_in: 100 } as Clip);
  const range = (label: string, start: number) => ({ kind: "footage", url: "u", file: "f", start, end: start + 4, label, notes: [], media: "m7" });
  p.script = { source: "doc", blocks: [range("first", 272.2), range("second", 100)] } as unknown as Project["script"];
  expect(scriptOrder(p)).toEqual([]);
  p.script = { source: "doc", blocks: [range("second", 100), range("first", 272.2)] } as unknown as Project["script"];
  expect((scriptOrder(p) as Record<string, unknown>[]).map((issue) => [issue.kind, issue.range])).toEqual([["script_order", "first"]]);
});

test("one_range_played_late_doesnt_put_every_range_after_it_out_of_order", () => {
  // Loop 7 R4 (Helpful Son): one range matched far along made 69 flags.
  const p = footageProject();
  const shot = p.clips[0] as Clip;
  const at = (id: string, start: number, source: number) => ({ ...shot, id, start, duration: 60, source_in: source }) as Clip;
  p.clips = [at("a", 0, 10), at("b", 900, 20), at("c", 120, 30), at("d", 240, 40), at("e", 360, 50)];
  const range = (label: string, start: number) => ({ kind: "footage", url: "u", file: "f", start, end: start + 1, label, notes: [], media: "m7" });
  p.script = { source: "doc", blocks: [range("A", 10), range("B", 20), range("C", 30), range("D", 40), range("E", 50)] } as unknown as Project["script"];
  expect((scriptOrder(p) as Record<string, unknown>[]).map((issue) => issue.range)).toEqual(["B"]);
});

test("narration_coming_in_on_the_footages_last_word_is_flagged", () => {
  // The clips meet cleanly but the voice runs into the narration (Bookkeeper v5: "the voiceover starts before the real sound audio is finished").
  const p = footageProject();
  (p.clips.find((clip) => clip.id === "c25") as { duration: number }).duration = 79;
  const a2 = addTrack(p, "audio");
  p.media.push({ id: "vo", name: "Cut-in 1", path: "/vo.mp3", kind: "audio", duration: 10, width: 0, height: 0, fps: 0, has_audio: true });
  // "baby." ends at frame 78; the narration at 80 leaves 2 frames.
  p.clips.push(sound("n1", a2, "vo", 80, 60, { name: "Voice-over" }));
  const heard = new Map([["m7", TEASER]]);
  expect((narrationInFootage(p, heard) as Record<string, unknown>[]).map((issue) => [issue.kind, issue.at, issue.speech_until])).toEqual([["voiceover_in_footage", 80, 78]]);
  // A quarter of a second after it: room enough.
  (p.clips.at(-1) as { start: number }).start = 86;
  expect(narrationInFootage(p, heard)).toEqual([]);
});

test("narration_over_the_footages_own_sound_is_flagged_either_way", () => {
  const p = footageProject();
  const a2 = addTrack(p, "audio");
  p.media.push({ id: "vo", name: "Cut-in 1", path: "/vo.mp3", kind: "audio", duration: 10, width: 0, height: 0, fps: 0, has_audio: true });
  // The voice-over starts at 100 while the footage's sound runs to 150.
  p.clips.push(sound("n1", a2, "vo", 100, 90, { name: "Voice-over" }));
  expect((narrationInFootage(p) as Record<string, unknown>[]).map((issue) => [issue.kind, issue.at])).toEqual([["voiceover_in_footage", 100]]);
  // Starting as the footage ends: fine.
  (p.clips.at(-1) as { start: number }).start = 150;
  expect(narrationInFootage(p)).toEqual([]);
  // The footage's sound back at 200 while the narration talks to 240.
  p.clips.push(sound("c27", p.tracks.find((track) => track.kind === "audio")!.id, "m7", 200, 60, { source_in: 300 }));
  expect((narrationInFootage(p) as Record<string, unknown>[]).map((issue) => [issue.kind, issue.at])).toEqual([["voiceover_in_footage", 200]]);
});

test("a_cut_in_showing_footage_that_only_plays_later_is_flagged", () => {
  const p = footageProject();
  const a1 = p.tracks.find((track) => track.kind === "audio")!.id;
  const v2 = addTrack(p, "video");
  const range = (label: string, start: number) => ({ kind: "footage", url: "u", file: "f", start, end: start + 4, label, notes: [], media: "m7" });
  p.script = { source: "doc", blocks: [range("teaser", 272.2), range("later", 100)] } as unknown as Project["script"];
  // "later" plays at 3000 with its sound; a cut-in at 300 shows a moment of it.
  p.clips.push({ ...(p.clips[0] as Clip), id: "c26", start: 3000, source_in: 100 } as Clip);
  p.clips.push(sound("c27", a1, "m7", 3000, 150, { source_in: 100 }));
  p.clips.push({ ...(p.clips[0] as Clip), id: "c28", track: v2, start: 300, duration: 60, source_in: 101 } as Clip);
  expect((footageAhead(p, 0) as Record<string, unknown>[]).map((issue) => [issue.kind, issue.clip, issue.shows])).toEqual([["footage_ahead", "c28", "later"]]);
  // In the intro, or teasing what plays right after it: fine.
  expect(footageAhead(p, 400)).toEqual([]);
  (p.clips.find((clip) => clip.id === "c26") as { start: number }).start = 600;
  (p.clips.find((clip) => clip.id === "c27") as { start: number }).start = 600;
  expect(footageAhead(p, 0)).toEqual([]);
});

test("a_caption_that_isnt_what_is_said_is_flagged", () => {
  const p = footageProject();
  const v2 = addTrack(p, "video");
  // "Come on, baby." said 1.8–2.6 s into the clip.
  p.clips.push({ ...words("wrong", v2, "Come on. Come out here.", 54, 24), name: "Caption · Officer" });
  p.clips.push({ ...words("right", v2, "Start us a medic right now in the backyard.", 5, 40), name: "Caption · Officer" });
  const issues = textNotSaid(p, new Map([["m7", TEASER]])) as Record<string, unknown>[];
  expect(issues.map((issue) => issue.clip)).toEqual(["wrong"]);
});

test("a line said over another's is what that one stacked beside it says, not words missing from it", () => {
  // Predator Doctor's "No. Absolutely not." under the detective's line: here "Come on, baby." over the medic call's end.
  const p = footageProject();
  const v2 = addTrack(p, "video");
  const v3 = addTrack(p, "video");
  p.clips.push({ ...words("short", v2, "Come on, baby.", 20, 64), name: "Subtitle · Victim" });
  expect((textNotSaid(p, new Map([["m7", TEASER]])) as Record<string, unknown>[]).map((issue) => issue.clip)).toEqual(["short"]);
  p.clips.push({ ...words("stacked", v3, "Start us a medic right now in the backyard.", 5, 40), name: "Subtitle · Officer" });
  expect(textNotSaid(p, new Map([["m7", TEASER]]))).toEqual([]);
});

test("a stacked subtitle (overlap) on its own track covers the speech under it", () => {
  const p = footageProject();
  const stacked = addTrack(p, "video");
  const end = Math.max(...p.clips.map((clip) => clip.start + clip.duration));
  p.clips.push({ ...words("all", stacked, "everything", 0, end), name: "Subtitle · Officer" });
  expect(unsubtitledSpeech(p, new Map([["m7", TEASER]]))).toEqual([]);
});

test("a caption over silent footage (B-roll under a narration) is flagged as unheard", () => {
  const p = footageProject();
  const v2 = addTrack(p, "video");
  const end = Math.max(...p.clips.map((clip) => clip.start + clip.duration));
  p.clips.push({ ...words("over", v2, "Start us a medic right now.", end + 30, 40), name: "Caption · Officer" });
  const issues = textNotSaid(p, new Map([["m7", TEASER]])) as Record<string, unknown>[];
  expect(issues.map((issue) => [issue.kind, issue.clip])).toEqual([["subtitle_unheard", "over"]]);
});

test("footage cut inside a word is flagged, with where the word ends; a cut the next clip carries on isn't", () => {
  // Corrupt Cop's "Unintentionally, sir." cut before "sir" finished: here "baby." (274.45–274.8) is cut at 274.6.
  const p = footageProject();
  const sound25 = p.clips.find((clip) => clip.id === "c25") as AudioClip;
  sound25.duration = 72;
  const issues = cutMidWord(p, new Map([["m7", TEASER]])) as Record<string, unknown>[];
  expect(issues).toEqual([{ kind: "cut_mid_word", clip: "c25", at: 72, side: "out", word: "baby.", word_ends: 274.8, fix: expect.stringContaining("extend_clip") }]);
  // The same moment carried on by the next clip: no cut heard.
  p.clips.push(sound("c26", sound25.track, "m7", 72, 30, { source_in: 274.6 }));
  expect(cutMidWord(p, new Map([["m7", TEASER]]))).toEqual([]);
  // A word the transcriber squeezed to 40 ms is still heard for ~0.2 s: Corrupt Cop's "sir." (286.62–286.66) cut at 286.69.
  const squeezed = bodycam([["Unintentionally,", 285.84, 286.56], ["sir.", 286.62, 286.66]]);
  const short = footageProject();
  Object.assign(short.clips.find((clip) => clip.id === "c25")!, { source_in: 285.0, duration: 51 });
  expect(cutMidWord(short, new Map([["m7", squeezed]]))).toEqual([{ kind: "cut_mid_word", clip: "c25", at: 51, side: "out", word: "sir.", word_ends: 286.82, fix: expect.stringContaining("extend_clip") }]);
  // Played past the word: nothing to say.
  p.clips.pop();
  sound25.duration = 80;
  expect(cutMidWord(p, new Map([["m7", TEASER]]))).toEqual([]);
  // 0.02 s of "baby." (from 274.45) at the cut: below the margin elsewhere, heard beside a cut-in (R3, Nov 1: "Okay." and "shit").
  sound25.duration = 68;
  expect(cutMidWord(p, new Map([["m7", TEASER]]))).toEqual([]);
  p.clips.push(sound("vo1", sound25.track, "vo", 76, 60, { name: "Voice-over" }));
  expect((cutMidWord(p, new Map([["m7", TEASER]])) as Record<string, unknown>[]).map((issue) => [issue.clip, issue.side, issue.word])).toEqual([["c25", "out", "baby."]]);
  // Footage coming back after a narration in the middle of a word: trimmed past it, never extended into the room (R4V).
  p.clips.pop();
  sound25.duration = 80;
  Object.assign(sound25, { source_in: 274.6, start: 200 });
  p.clips.push(sound("vo2", sound25.track, "vo", 140, 52, { name: "Voice-over" }));
  const [back] = cutMidWord(p, new Map([["m7", TEASER]])) as Record<string, unknown>[];
  expect(back).toMatchObject({ clip: "c25", side: "in", word: "baby.", fix: expect.stringContaining("trim its start to after the word (to 274.9 s") });
  // The line's own first word cut there is put back, never trimmed off: an intro teaser after its hook (JJ, Nov 11, "We were out there").
  const opening = bodycam([["We", 274.45, 274.8], ["were", 274.85, 275.1]]);
  const [own] = cutMidWord(p, new Map([["m7", opening]])) as Record<string, unknown>[];
  expect(own).toMatchObject({ clip: "c25", side: "in", word: "We", fix: expect.stringContaining("extend_clip") });
});

test("a desktop profile's lines are timed to the narration that says them, and flagged when they're off it", () => {
  const p = footageProject();
  const heard = spokenWords(p, new Map([["m7", TEASER]]));
  // "medic" at 272.79 s is frame 18; "baby" at 274.62 s is frame 73; "goddamn" never comes before frame 60 in order.
  expect(lineFrames(["- MEDIC IN THE BACKYARD", "- BABY", "- NOT SAID HERE"], heard, 0, 150)).toEqual([18, 73, null]);
  // "sept" is heard as the start of "september" ("fired" is too short a stem to tie it).
  expect(lineFrames(["- FIRED SEPT. 9"], [[40, "fir"], [44, "september"]], 0, 150)).toEqual([44]);
  p.markers = [{ frame: 120, name: "desktop line", note: "- MEDIC IN THE BACKYARD" }];
  expect(calloutTiming(p, new Map([["m7", TEASER]]))).toEqual([{ kind: "profile_line_off_speech", start: 120, said_at: 18, text: "- MEDIC IN THE BACKYARD" }]);
  p.markers = [{ frame: 20, name: "desktop line", note: "- MEDIC IN THE BACKYARD" }];
  expect(calloutTiming(p, new Map([["m7", TEASER]]))).toEqual([]);
});

test("speech heard with no subtitle or caption on screen is unsubtitled_speech, the intro's too; a caption over it covers it", () => {
  const p = footageProject();
  const found = unsubtitledSpeech(p, new Map([["m7", TEASER]])) as Record<string, unknown>[];
  expect(found.length).toBeGreaterThan(0);
  expect(found[0]).toMatchObject({ kind: "unsubtitled_speech" });
  const v2 = addTrack(p, "video");
  const end = Math.max(...p.clips.map((clip) => clip.start + clip.duration));
  p.clips.push({ ...words("all", v2, "everything", 0, end), name: "Caption · Officer" });
  expect(unsubtitledSpeech(p, new Map([["m7", TEASER]]))).toEqual([]);
  // A stretch Scribe itself was unsure of is evidence for hearing it again, not merely for captioning it.
  const unsure: Transcript = structuredClone(TEASER);
  for (const word of unsure.words) word.confidence = 0.2;
  p.clips = p.clips.filter((clip) => clip.id !== "all");
  const flagged = unsubtitledSpeech(p, new Map([["m7", unsure]])) as Record<string, unknown>[];
  expect(flagged[0]).toMatchObject({ kind: "unsubtitled_speech", low_confidence_words: expect.any(Number) });
  expect(String(flagged[0]!.fix)).toContain("transcribe this range again");
  // A music event covering the span is evidence in the finding when Scribe was sure of the words.
  const noisy: Transcript = structuredClone(TEASER);
  noisy.events = [{ start: 272.3, end: 273.7, label: "music" }];
  const explained = unsubtitledSpeech(p, new Map([["m7", noisy]])) as Record<string, unknown>[];
  const first = explained.find((issue) => String(issue.words).startsWith("Start us"));
  expect(first).toMatchObject({ sound_event: "music", sound_event_coverage: expect.any(Number) });
  expect(String(first!.fix)).toContain("mostly music rather than speech");
  // When every word there was low-confidence too, the noise explains them away rather than costing a fix.
  for (const word of noisy.words) word.confidence = 0.2;
  const explainedAway = unsubtitledSpeech(p, new Map([["m7", noisy]])) as Record<string, unknown>[];
  expect(explainedAway.some((issue) => String(issue.words).startsWith("Start us"))).toBe(false);
  // Older transcripts have no events and are audited exactly as before.
  expect(unsubtitledSpeech(p, new Map([["m7", TEASER]])).some((issue) => String((issue as Record<string, unknown>).words).startsWith("Start us"))).toBe(true);
});

test("words on screen after they're said are late, with where they should start; before them is right", () => {
  // "medic" is heard at frame 18 (272.79 s); a label naming it at frame 40 comes too late.
  const p = footageProject();
  const v2 = addTrack(p, "video");
  const label = (id: string, start: number, text: string, name = "Label"): TextClip =>
    ({ id, track: v2, start, duration: 45, color: "red", fade_in: 0, fade_out: 0, keyframes: {}, type: "text", name, text, style: {}, transform: { x: 0, y: 0, scale: 1, rotation: 0 }, animation: { preset: "none", duration: 0, stagger: 0 }, opacity: 1 }) as unknown as TextClip;
  p.clips.push(label("t1", 40, "MEDIC CALLED"), label("t2", 0, "BACKYARD"), label("t3", 40, "medic", "Subtitle · Officer"));
  const issues = textLate(p, new Map([["m7", TEASER]])) as Record<string, unknown>[];
  expect(issues).toEqual([{ kind: "text_late", clip: "t1", start: 40, said_at: 18, start_by: 0, text: "MEDIC CALLED" }]);
  // A desktop line typed after its words too.
  p.clips = p.clips.filter((clip) => clip.type !== "text");
  p.markers = [{ frame: 60, name: "desktop line", note: "- Baby in the backyard" }];
  expect((textLate(p, new Map([["m7", TEASER]])) as Record<string, unknown>[]).map((issue) => issue.kind)).toEqual(["text_late"]);
});

test("a label up with a cut-in's picture, its narration in the room after it, isn't late for the word said on the tape before", () => {
  // R2V, Nov 1: "(ILLUSTRATIVE)" labels on the flash into a cut-in were flagged against the tape's own "knife" just before.
  const p = footageProject();
  const v2 = addTrack(p, "video");
  const a5 = addTrack(p, "audio");
  // "medic" is heard at frame 18; the cut-in's picture starts at 40, its narration 8 frames later (the room).
  p.clips.push({ id: "vo", track: a5, start: 48, duration: 90, color: "purple", fade_in: 0, fade_out: 0, type: "audio", name: "Voice-over", media: "m7", source_in: 0, speed: 1, volume_db: -60, muted: true } as never);
  p.clips.push({ id: "t1", track: v2, start: 40, duration: 45, color: "red", fade_in: 0, fade_out: 0, keyframes: {}, type: "text", name: "Label", text: "MEDIC CALLED", style: {}, transform: { x: 0, y: 0, scale: 1, rotation: 0 }, animation: { preset: "none", duration: 0, stagger: 0 }, opacity: 1 } as never);
  expect(textLate(p, new Map([["m7", TEASER]]))).toEqual([]);
});

test("a horror title's words on the voice land where the voice says them, in order, and a number as it's said", () => {
  // "PRISON FAITH BAPTIZED" over "…in prison, he found faith and was baptized", from frame 1175.
  const heard: [number, string][] = [[1100, "prison"], [1182, "in"], [1190, "prison"], [1230, "found"], [1240, "faith"], [1300, "was"], [1310, "baptiz"]];
  expect(wordFrames(["PRISON", "FAITH", "BAPTIZED"], heard, 1175, 1355)).toEqual([1190, 1240, 1310]);
  // "8 ARRESTED" over "arrested eight people … arrested": the eight, then the arrested after it.
  expect(wordFrames(["8", "ARRESTED"], [[4350, "arrest"], [4360, "eight"], [4370, "people"], [4400, "arrest"]], 4345, 4515)).toEqual([4360, 4400]);
  // A word the voice doesn't say goes between its neighbours; none said: null (the plan's own words_at stays asked for).
  expect(wordFrames(["ONE", "WORD", "SAID"], [[10, "one"], [40, "said"]], 0, 100)).toEqual([10, 25, 40]);
  expect(wordFrames(["NOT", "HERE"], [[10, "else"]], 0, 100)).toBeNull();
});

// #78: "filter ← textNotSaid ← auditedGently" in holds of up to 47 s. Each line filtered every word heard and every
// line, and each cut walked its tape's every word. A 40-minute edit cut every 2 s with a line every 2 s: measured on
// mandalorian (Dec 5) 270 ms before, 34 ms now, the same 400 lines found.
test("text not said on a long edit of thousands of cuts and lines takes a moment", () => {
  const p = newProject("p", "footage", SETTINGS);
  const minutes = 40;
  p.media.push({ id: "m", name: "tape", path: "/t.mp4", kind: "video", duration: minutes * 60, width: 1920, height: 1080, fps: 30, has_audio: true });
  const v1 = p.tracks.find((track) => track.kind === "video")!.id;
  const a1 = p.tracks.find((track) => track.kind === "audio")!.id;
  const [v2, v3] = [addTrack(p, "video"), addTrack(p, "video")];
  const vocabulary = ["come", "on", "baby", "start", "us", "a", "medic", "right", "now", "in", "the", "backyard", "sir", "get", "out"];
  const said = Array.from({ length: Math.floor((minutes * 60) / 0.3) }, (_, i): [string, number, number] => [vocabulary[(i * 7) % vocabulary.length]!, i * 0.3, i * 0.3 + 0.25]);
  for (let second = 0; second < minutes * 60; second += 2) {
    p.clips.push({ id: `v${second}`, track: v1, start: second * 30, duration: 60, color: "blue", fade_in: 0, fade_out: 0, type: "video", media: "m", source_in: second, speed: 1, transform: { x: 0, y: 0, scale: 1, rotation: 0 }, opacity: 1 } as Clip);
    p.clips.push(sound(`a${second}`, a1, "m", second * 30, 60, { source_in: second }));
    const at = Math.floor(second / 0.3);
    // Every third line has a word nobody says.
    const text = said.slice(at, at + 5).map(([word], k) => (k === 2 && second % 6 === 0 ? "zebra" : word)).join(" ");
    p.clips.push({ ...words(`t${second}`, second % 4 === 0 ? v2 : v3, text, second * 30, 75), name: "Subtitle · Officer" });
  }
  const heard = new Map([["m", bodycam(said)]]);
  const started = performance.now();
  const issues = textNotSaid(p, heard) as Record<string, unknown>[];
  expect(performance.now() - started).toBeLessThan(150);
  expect(issues.length).toBe(400);
  expect(new Set(issues.map((issue) => issue.kind))).toEqual(new Set(["text_not_said"]));
});
