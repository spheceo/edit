import { afterAll, beforeAll, expect, test } from "bun:test";

import { apply, applyWith, audit, BOARD_MARKER, BOARD_SHUTTER, hooks, needs, type Assets } from "../src/edit_plan.ts";
import { frameKey } from "../src/desktop_screen.ts";
import { frames } from "../src/markers.ts";
import type { Project, TextClip, VideoClip } from "../src/model.ts";
import { native } from "../src/native/index.ts";
import { sample, trackOf } from "../src/project.ts";
import { fixtureHome } from "./helpers/home.ts";
import { clip, clipNamed, media, project, stubNative } from "./helpers/model.ts";

// People and faces aren't here: the plan's hooks into them do nothing.
const saved = { ...hooks };
beforeAll(() => {
  stubNative();
  hooks.oneColourPerPerson = () => [];
  hooks.textOnFaces = () => [];
  hooks.picturesOnFaces = () => [];
});
afterAll(() => Object.assign(hooks, saved));

const issuesOf = (p: Project) => audit(p).issues as Record<string, unknown>[];
const kinds = (p: Project, kind: string) => issuesOf(p).filter((issue) => issue.kind === kind);
const valid = (p: Project) => expect(native().projectValidate(JSON.stringify(p))).toBeNull();

test("named_references_and_intermediate_overlaps", () => {
  const p = project("plan");
  const result = apply(p, [
    { op: "add", as: "first", clip: { type: "solid", track: "v1", start: 0, duration: 30, fill: [0, 0, 0, 1] } },
    { op: "add", as: "next", clip: { type: "solid", track: "v1", start: 0, duration: 30, fill: [1, 1, 1, 1] } },
    { op: "update", select: { ids: [{ $ref: "next" }] }, patch: { start: 30 } },
  ]);
  expect(p.clips.length).toBe(2);
  expect(result.results.length).toBe(3);
  expect(p.clips[1]!.start).toBe(30);
  expect(issuesOf(p)).toEqual([]);
});

test("a_clip_left_over_another_goes_onto_its_own_track_above", () => {
  const p = project("plan");
  apply(p, [
    { op: "add", clip: { type: "solid", track: "v1", start: 0, duration: 30, fill: [0, 0, 0, 1] } },
    { op: "add", clip: { type: "solid", track: "v1", start: 30, duration: 30, fill: [1, 1, 1, 1] } },
  ]);
  const [first, second] = p.clips.map((one) => one.id);
  // Lengthened over its neighbour: kept, on a track just above v1.
  const result = apply(p, [{ op: "update", select: { ids: [first!] }, patch: { duration: 45 } }]);
  expect(result.separated).toEqual([first!]);
  const moved = p.clips.find((one) => one.id === first)!;
  expect(moved.duration).toBe(45);
  expect(moved.track).not.toBe("v1");
  const order = p.tracks.map((track) => track.id);
  expect(order.indexOf(moved.track)).toBe(order.indexOf("v1") + 1);
  expect(p.clips.find((one) => one.id === second)!.track).toBe("v1");
  valid(p);
});

test("a_pause_holds_the_frame_before_with_its_words_typed_small", () => {
  const p = project("plan");
  p.media.push(media({ id: "m1", name: "room", path: "/r.mp4", kind: "video", duration: 600, width: 720, height: 480, has_audio: false }));
  apply(p, [{ op: "add", clip: { type: "video", track: "v1", start: 0, duration: 300, media: "m1", source_in: 10, transform: { x: 0, y: 0, scale: 1.3, rotation: 0 } } }]);
  apply(p, [{ op: "pause", start: 120, end: 210, text: "June 2013" }]);
  const held = p.clips.find((one) => one.name === "Pause") as VideoClip;
  // The frame before 120 (119): 10 s in + 119 frames at 30 fps.
  expect(held.source_in).toBeCloseTo(10 + 119 / 30, 3);
  expect(held.speed).toBe(0.05);
  // The push-in stops at what the 720×480 source holds (×1.368), not at the uncapped 1.3 × 1.08 (#161).
  expect(held.keyframes!.scale!.at(-1)!.value).toBeCloseTo(1.368, 3);
  const words = p.clips.find((one) => one.name === "Pause · words") as TextClip;
  expect(words.text).toBe("June 2013");
  expect(words.transform.x).toBeLessThan(0);
  expect(words.transform.y).toBeGreaterThan(0);
  valid(p);
  expect(() => apply(p, [{ op: "pause", start: 400, end: 480 }])).toThrow("no footage on the timeline at frame 399");
});

test("a_picture_popping_up_without_a_sound_is_flagged", () => {
  const p = project("plan");
  p.media.push(media({ id: "m1", name: "photo", path: "/p.jpg", kind: "image", duration: 5, width: 800, height: 800, has_audio: false }));
  p.media.push(media({ id: "s1", name: "click", path: "/c.wav", kind: "audio", duration: 0.2, has_audio: true }));
  apply(p, [
    { op: "add", clip: { type: "solid", track: "v1", start: 0, duration: 600, fill: [0, 0, 0, 1] } },
    { op: "add", clip: { type: "video", track: "new", start: 100, duration: 90, media: "m1", name: "File Viewer · Ava" } },
    { op: "add", clip: { type: "video", track: "new", start: 300, duration: 90, media: "m1", name: "File Viewer · Ava" } },
    { op: "add", clip: { type: "audio", track: "new", start: 290, duration: 6, media: "s1", name: "Click" } },
  ]);
  expect(kinds(p, "silent_popup").map((issue) => issue.at)).toEqual([100]);
});

test("linked_halves_move_and_go_together_and_add_needs_times", () => {
  const p = project("plan");
  apply(p, [
    { op: "add", as: "card", clip: { type: "solid", track: "v1", start: 0, duration: 30, fill: [0, 0, 0, 1], link: "l1" } },
    { op: "add", as: "words", clip: { type: "solid", track: "new", start: 0, duration: 30, fill: [1, 1, 1, 1], link: "l1" } },
  ]);
  const card = p.clips[0]!.id;
  apply(p, [{ op: "update", select: { ids: [card] }, patch: { start: 10, duration: 20 } }]);
  expect(p.clips.every((own) => own.start === 10 && own.duration === 20)).toBe(true);
  apply(p, [{ op: "delete", select: { ids: [p.clips[0]!.id] } }]);
  expect(p.clips).toEqual([]);
  expect(() => apply(p, [{ op: "add", clip: { type: "solid", fill: [0, 0, 0, 1] } }])).toThrow("clip.start is required");
});

test("three_linked_clips_move_their_partner_once_and_ids_are_unique_across_collections", () => {
  const p = project("plan");
  apply(p, [
    { op: "add", as: "a", clip: { type: "solid", track: "v1", start: 0, duration: 30, fill: [0, 0, 0, 1], link: "l1" } },
    { op: "add", as: "b", clip: { type: "solid", track: "new", start: 0, duration: 30, fill: [1, 1, 1, 1], link: "l1" } },
    { op: "add", as: "c", clip: { type: "solid", track: "new", start: 0, duration: 30, fill: [1, 0, 0, 1], link: "l1" } },
  ]);
  const [a, b] = p.clips.map((one) => one.id);
  apply(p, [{ op: "update", select: { ids: [a!, b!] }, patch: { start: 10 } }]);
  // The unselected partner follows once, not once per selected clip.
  expect(p.clips.map((one) => one.start)).toEqual([10, 10, 10]);
  // A clip may not take a track's (or any other collection's) id.
  expect(() => apply(project("plan"), [{ op: "add", clip: { id: "v1", type: "solid", track: "v2", start: 0, duration: 30, fill: [0, 0, 0, 1] } }])).toThrow("already used");
});

test("update_can_move_clips_to_a_new_track", () => {
  const p = project("plan");
  apply(p, [
    { op: "add", as: "a", clip: { type: "solid", track: "v1", start: 0, duration: 30, fill: [0, 0, 0, 1] } },
    { op: "update", select: { ids: [{ $ref: "a" }] }, patch: { track: "new" } },
  ]);
  expect(p.clips[0]!.track).not.toBe("v1");
  expect(trackOf(p, p.clips[0]!.track)).toBeDefined();
});

const footage = () =>
  media({ id: "m1", name: "f", path: "/f.mp4", kind: "video", duration: 600, width: 1920, height: 1080, has_audio: false });

test("the_same_broll_moment_twice_is_flagged", () => {
  const p = project("plan");
  p.media.push(footage());
  apply(p, [
    { op: "add", clip: { type: "solid", track: "v1", start: 0, duration: 900, fill: [0, 0, 0, 1] } },
    // Two cuts of one moment, butted: one shot.
    { op: "add", clip: { type: "video", track: "new", media: "m1", source_in: 10, start: 0, duration: 60 } },
    { op: "add", clip: { type: "video", track: "v2", media: "m1", source_in: 11, start: 60, duration: 60 } },
    // The same moment again, later.
    { op: "add", clip: { type: "video", track: "v2", media: "m1", source_in: 10.5, start: 600, duration: 90 } },
  ]);
  expect(kinds(p, "repeated_broll").length).toBe(2);
  // A drawn still on two screens (a Windows screen's wallpaper, a window frame) is no moment of footage.
  p.media.push(media({ id: "wall", name: "wallpaper", path: "/wall.png", kind: "image", duration: 30, width: 1920, height: 1080 }));
  apply(p, [
    { op: "add", clip: { type: "video", track: "new", media: "wall", source_in: 0, start: 200, duration: 90, name: "Desktop · wallpaper" } },
    { op: "add", clip: { type: "video", track: "new", media: "wall", source_in: 0, start: 700, duration: 90, name: "Desktop · wallpaper" } },
  ]);
  expect(kinds(p, "repeated_broll").length).toBe(2);
});

test("a_persons_photo_in_cut_in_after_cut_in_is_flagged", () => {
  // Jones JJ, Helpful Son (Oct 31): "why do we show this image in simply every cut in?"
  const p = project("plan");
  p.media.push(footage(), media({ id: "vo", name: "vo", path: "/vo.wav", kind: "audio", duration: 600 }));
  p.media.push(media({ id: "face", name: "face", path: "/face.png", kind: "image", duration: 30, width: 800, height: 800 }));
  const ops: Record<string, unknown>[] = [{ op: "add", clip: { type: "video", track: "v1", media: "m1", source_in: 0, start: 0, duration: 3000 } }];
  for (let i = 0; i < 5; i++) {
    ops.push({ op: "add", clip: { type: "audio", track: "new", media: "vo", source_in: i * 10, start: 300 + i * 500, duration: 200, name: "Voice-over" } });
    if (i < 4) ops.push({ op: "add", clip: { type: "video", track: "new", media: "face", source_in: 0, start: 330 + i * 500, duration: 90, name: "File Viewer · Chandler" } });
  }
  // The window's own frame, in every File Viewer, is no one's face.
  p.media.push(media({ id: "chrome", name: "desktop-window-file-viewer-v2-1076x648-e.png", path: "/home/graphics/desktop-window-file-viewer.png", kind: "image", duration: 30, width: 1076, height: 648 }));
  for (let i = 0; i < 5; i++) ops.push({ op: "add", clip: { type: "video", track: "new", media: "chrome", source_in: 0, start: 330 + i * 500, duration: 90, name: "File Viewer" } });
  apply(p, ops);
  const found = kinds(p, "face_overused");
  expect(found.length).toBe(1);
  expect(found[0]!.cut_ins).toBe(4);
  // In two cut-ins it's where they're named and where the story turns: no flag.
  apply(p, [{ op: "delete", select: { ids: p.clips.filter((c) => c.name === "File Viewer · Chandler").slice(2).map((c) => c.id) } }]);
  expect(kinds(p, "face_overused").length).toBe(0);
});

test("an_interrogation_countdown_runs_from_the_date", () => {
  // Jones JJ, 20-Year-Old (Oct 31): "It should start from the point where we say the date… and it should say 'interrogation starts in'".
  const late = project("plan");
  late.style = "interrogation";
  late.media.push(footage());
  apply(late, [
    { op: "add", clip: { type: "video", track: "v1", media: "m1", source_in: 0, start: 0, duration: 900 } },
    { op: "date_title", text: "March 16, 2024", place: "Austin, Texas", start: 60, end: 200 },
    { op: "countdown", start: 450, end: 600 },
  ]);
  expect(kinds(late, "countdown_late").length).toBe(1);
  const right = project("plan");
  right.style = "interrogation";
  right.media.push(footage());
  apply(right, [
    { op: "add", clip: { type: "video", track: "v1", media: "m1", source_in: 0, start: 0, duration: 900 } },
    { op: "date_title", text: "March 16, 2024", place: "Austin, Texas", start: 60, end: 200 },
    { op: "countdown", start: 60, end: 600 },
  ]);
  expect(kinds(right, "countdown_late").length).toBe(0);
  apply(right, [{ op: "countdown", start: 60, end: 600, label: "Interrogation resumes in" }]);
  expect(kinds(right, "countdown_late").length).toBe(1);
});

test("a_new_picture_after_the_last_page_is_flagged", () => {
  // Jones JJ, OnlyFans (Oct 31): "We'd rather just stay on the previous screen and have that written out as well".
  const p = project("plan");
  p.style = "interrogation";
  p.media.push(footage(), media({ id: "mug", name: "mug", path: "/mug.png", kind: "image", duration: 30, width: 800, height: 1000 }));
  apply(p, [
    { op: "add", clip: { type: "video", track: "v1", media: "m1", source_in: 0, start: 0, duration: 900 } },
    { op: "add", clip: { type: "video", track: "new", media: "mug", source_in: 0, start: 600, duration: 300, name: "Resolution · mugshot" } },
    { op: "add", clip: { type: "text", track: "new", start: 600, duration: 180, text: "He was charged.", name: "Resolution · page 1" } },
    { op: "add", clip: { type: "video", track: "new", media: "mug", source_in: 0, start: 780, duration: 120, name: "Resolution · mugshot full" } },
  ]);
  expect(kinds(p, "end_new_picture").length).toBe(1);
  apply(p, [{ op: "delete", select: { ids: [p.clips.find((c) => c.name === "Resolution · mugshot full")!.id] } }]);
  expect(kinds(p, "end_new_picture").length).toBe(0);
});

test("a_clip_stacked_on_its_own_copy_is_flagged", () => {
  const p = project("plan");
  p.media.push(footage());
  apply(p, [
    { op: "add", clip: { type: "video", track: "v1", media: "m1", source_in: 3, start: 0, duration: 90, name: "Cut-in 3 · Desktop · Notepad" } },
    { op: "add", clip: { type: "video", track: "new", media: "m1", source_in: 3, start: 0, duration: 90, name: "Cut-in 3 · Desktop · Notepad" } },
    { op: "add", clip: { type: "video", track: "new", media: "m1", source_in: 3, start: 30, duration: 60 } },
  ]);
  expect(kinds(p, "stacked_copies").map((issue) => issue.count)).toEqual([1]);
});

test("the_same_picture_brought_in_twice_is_one_picture", () => {
  const p = project("plan");
  p.media.push(footage());
  p.media.push(media({ id: "n1", name: "An inside look.png", path: "/a.png", kind: "image", duration: 30, width: 1200, height: 800 }));
  p.media.push(media({ id: "n2", name: "An inside look.png", path: "/b.png", kind: "image", duration: 30, width: 1200, height: 800 }));
  apply(p, [
    { op: "add", clip: { type: "video", track: "v1", media: "m1", source_in: 0, start: 0, duration: 3000 } },
    { op: "add", clip: { type: "video", track: "new", media: "n1", source_in: 0, start: 100, duration: 90 } },
    { op: "add", clip: { type: "video", track: "new", media: "n2", source_in: 0, start: 2000, duration: 90 } },
  ]);
  expect(kinds(p, "repeated_picture").map((issue) => issue.at)).toEqual([[100, 2000]]);
});

test("a_pause_starting_off_the_zoom_of_the_shot_before_is_flagged", () => {
  const p = project("plan");
  p.media.push(footage());
  apply(p, [
    { op: "add", clip: { type: "video", track: "v1", media: "m1", source_in: 0, start: 0, duration: 78, transform: { x: 0, y: 0, scale: 1.6, rotation: 0 }, keyframes: { scale: [{ frame: 0, value: 1.63, ease: "linear" }, { frame: 77, value: 1.65, ease: "linear" }] } } },
    { op: "add", clip: { type: "video", track: "new", media: "m1", source_in: 4, speed: 0.05, start: 78, duration: 90, name: "Pause", transform: { x: 0, y: 0, scale: 1.43, rotation: 0 } } },
  ]);
  expect(kinds(p, "pause_jump").map((issue) => [issue.from, issue.to])).toEqual([[1.65, 1.43]]);
});

test("a_long_shot_seen_for_a_moment_is_a_glimpse", () => {
  const p = project("plan");
  p.media.push(footage(), media({ id: "m2", name: "g", path: "/g.mp4", kind: "video", duration: 600, width: 1920, height: 1080 }));
  apply(p, [
    { op: "add", clip: { type: "video", track: "v1", media: "m1", source_in: 0, start: 0, duration: 300 } },
    // A 4 s B-roll shot, under a pause but for its first 6 frames and its last 12.
    { op: "add", clip: { type: "video", track: "v2", media: "m2", source_in: 0, start: 60, duration: 120 } },
    { op: "add", clip: { type: "video", track: "v3", media: "m1", source_in: 20, start: 66, duration: 102 } },
    // A shot held a whole second is no glimpse; a flash is meant to be quick.
    { op: "add", clip: { type: "video", track: "v2", media: "m2", source_in: 9, start: 200, duration: 30 } },
    { op: "add", clip: { type: "video", track: "v2", media: "m2", source_in: 9, start: 250, duration: 4, name: "Flash" } },
  ]);
  const found = kinds(p, "glimpse").map((issue) => [issue.start as number, issue.frames as number]).sort((a, b) => a[0]! - b[0]!);
  expect(found).toEqual([
    [60, 6],
    [168, 12],
  ]);
});

test("a_transition_without_a_sound_is_flagged", () => {
  const p = project("plan");
  p.media.push(media({ id: "s1", name: "whoosh", path: "/w.wav", kind: "audio", duration: 1 }));
  apply(p, [
    { op: "add", clip: { type: "solid", track: "v1", start: 0, duration: 300, fill: [0, 0, 0, 1] } },
    { op: "transition", kind: "drop", at: 100 },
    { op: "transition", kind: "flash", at: 200 },
    { op: "add", clip: { type: "audio", media: "s1", source_in: 0, start: 98, duration: 30 } },
  ]);
  const silent = kinds(p, "silent_transition");
  expect(silent.length).toBe(1);
  expect(silent[0]!.at).toBe(200);
});

test("long_broll_shots_and_music_that_outstays_its_song_are_flagged", () => {
  const p = project("plan");
  p.media.push(footage());
  p.media.push(media({ id: "song", name: "Song.wav", path: "/home/library/music/abc/Song.wav", kind: "audio", duration: 120 }));
  p.media.push(media({ id: "vo", name: "vo.mp3", path: "/vo.mp3", kind: "audio", duration: 30 }));
  apply(p, [
    { op: "add", clip: { type: "solid", track: "v1", start: 0, duration: 3000, fill: [0, 0, 0, 1] } },
    { op: "add", clip: { type: "video", track: "new", name: "Cut-in 1 · B-roll: a", media: "m1", source_in: 10, start: 0, duration: 120 } },
    { op: "add", clip: { type: "video", track: "v2", name: "Cut-in 1 · B-roll: b", media: "m1", source_in: 100, start: 120, duration: 150 } },
    { op: "add", clip: { type: "audio", track: "new", name: "Voice-over", media: "vo", source_in: 0, start: 0, duration: 600 } },
    // Thirty seconds of one song, stopping with ten seconds of narration left.
    { op: "add", clip: { type: "audio", track: "new", media: "song", source_in: 0, start: 0, duration: 300 } },
    { op: "add", clip: { type: "audio", track: "new", media: "song", source_in: 0, start: 1000, duration: 300 } },
    { op: "add", clip: { type: "audio", track: "new", media: "song", source_in: 0, start: 2000, duration: 900 } },
  ]);
  expect(kinds(p, "long_broll_shot").map((issue) => issue.seconds)).toEqual([5]);
  // A courtroom holds its hearing's shots (JJ, Nov 7).
  p.style = "courtroom";
  expect(kinds(p, "long_broll_shot")).toEqual([]);
  p.style = "bodycam";
  expect(kinds(p, "music_bed_long").map((issue) => issue.seconds)).toEqual([30]);
  expect(kinds(p, "music_repeated")[0]!.starts).toEqual([0, 1000, 2000]);
  expect(kinds(p, "music_stops_mid_narration").map((issue) => issue.narration_left)).toEqual([10]);
});

test("the_same_transitions_over_and_over_are_flagged", () => {
  const repeated = (list: string[]) => {
    const p = project("plan");
    const plan: unknown[] = [{ op: "add", clip: { type: "solid", track: "v1", start: 0, duration: 3000, fill: [0, 0, 0, 1] } }];
    list.forEach((kind, index) => plan.push({ op: "transition", kind, at: 100 + index * 200 }));
    apply(p, plan);
    return kinds(p, "repetitive_transitions");
  };
  // Drop in, dip out, cut-in after cut-in.
  const template = repeated(["drop", "dip", "drop", "dip", "drop", "dip", "drop", "dip"]);
  expect(template.length).toBe(1);
  expect(template[0]!.count).toBe(8);
  expect(repeated(["dip", "dip", "dip", "dip"]).length).toBe(1);
  // Varied for their moments: nothing to say.
  expect(repeated(["drop", "dip", "flash", "drop", "dip", "dip", "flash", "drop"])).toEqual([]);
});

test("a_subtitle_past_its_cut_is_flagged", () => {
  const p = project("plan");
  p.media.push(footage());
  apply(p, [
    // A cut: 0–100 from 10 s, then 100–200 from 50 s.
    { op: "add", clip: { type: "video", track: "v1", media: "m1", source_in: 10, start: 0, duration: 100 } },
    { op: "add", clip: { type: "video", track: "v1", media: "m1", source_in: 50, start: 100, duration: 100 } },
    // A split: 200–300 carries straight on from 300 (50 s + 100 frames).
    { op: "add", clip: { type: "video", track: "v1", media: "m1", source_in: 53.333333, start: 200, duration: 100 } },
    { op: "add", clip: { type: "text", track: "new", name: "Subtitle · A", start: 80, duration: 30, text: "over the cut" } },
    { op: "add", clip: { type: "text", track: "new", name: "Subtitle · A", start: 180, duration: 30, text: "over the split" } },
  ]);
  const past = kinds(p, "subtitle_past_cut");
  expect(past.length).toBe(1);
  expect(past[0]!.start).toBe(80);
});

function boardProject(photos: number): Project {
  const p = project("plan");
  for (let index = 1; index <= photos; index++) {
    p.media.push(media({ id: `m${index}`, name: "photo", path: "/p.jpg", kind: "image", duration: 30, width: 1200, height: 900 }));
  }
  return p;
}




test("an_evidence_boards_title_is_written_over_the_board_and_moves_with_it", () => {
  const p = boardProject(2);
  apply(p, [{ op: "evidence_board", start: 0, end: 200, title: "Nevaeh's account", items: [{ media: "m1", label: "the bed", at: 60 }, { media: "m2", label: "the window", at: 140 }] }]);
  const title = clipNamed(p, "Evidence board · title") as TextClip;
  const photo = clipNamed(p, "Evidence board · photo 1");
  expect([title.text, title.start, title.duration, title.style.font]).toEqual(["Nevaeh's account", 0, 200, "Reenie Beanie"]);
  // Above the photos, keeping its place on the board as the board drifts.
  const gap = (frame: number) => sample(photo.keyframes!.y!, frame - photo.start)! - sample(title.keyframes!.y!, frame)!;
  for (const frame of [photo.start, 100, 199]) expect(gap(frame)).toBeCloseTo(gap(photo.start), 0);
  expect(gap(photo.start)).toBeGreaterThan(0.3 * 1080);
});

test("an_evidence_board_shows_at_most_four_photos_side_by_side_each_a_beat_before_its_word_drifting_slowly", () => {
  // JJ, Mom & Teen v7: "far, far, far too rehearsed… a lot smoother"; Mom Leaves v5: "slower so we can actually see what is going on".
  const p = boardProject(4);
  const ats = [139, 165, 207, 243];
  const items = ats.map((at, index) => ({ media: `m${index + 1}`, label: "zip ties", at }));
  const result = apply(p, [{ op: "evidence_board", start: 100, end: 346, illustrative: true, items }]);
  // Paper, four photos and notes, the vignette, "Illustrative images".
  expect(p.clips.length).toBe(11);
  const report = result.results[0] as Record<string, unknown>;
  expect(report.end).toBe(346);
  expect(report.centred).toEqual(ats);
  const where: [number, number][] = [];
  ats.forEach((at, index) => {
    const photo = clipNamed(p, `Evidence board · photo ${index + 1}`);
    // In 20 frames before its word, fading in, held to the end.
    expect([photo.start, photo.start + photo.duration, photo.fade_in]).toEqual([at - 20, 346, 10]);
    const at0 = (param: string) => sample(photo.keyframes![param]!, 0)!;
    const atEnd = (param: string) => sample(photo.keyframes![param]!, photo.duration - 1)!;
    // On screen the whole time, and moving slowly (about a pixel a frame at most).
    for (const value of [at0("x"), atEnd("x")]) expect(Math.abs(value)).toBeLessThan(0.5 * 1920);
    for (const value of [at0("y"), atEnd("y")]) expect(Math.abs(value)).toBeLessThan(0.5 * 1080);
    expect(Math.abs(atEnd("y") - at0("y")) / photo.duration).toBeLessThan(1.2);
    expect(Math.abs(atEnd("x") - at0("x"))).toBeLessThan(0.5);
    where.push([at0("x"), at0("y")]);
  });
  // Two by two: left and right, top and bottom.
  expect(where[0]![0]).toBeLessThan(0);
  expect(where[1]![0]).toBeGreaterThan(0);
  expect(where[2]![1]).toBeGreaterThan(where[0]![1]);
  // Notes write on as their photo comes in.
  expect(clipNamed(p, "Evidence board · note 2").start).toBe(165 - 8);
  // Five is too many to read.
  expect(() => apply(boardProject(5), [{ op: "evidence_board", start: 0, items: [1, 2, 3, 4, 5].map((n) => ({ media: `m${n}`, at: n * 30 })) }])).toThrow("1 to 4 photos");
  // Every item needs at once one has it, in order, inside the board.
  const bad = boardProject(2);
  expect(() => apply(bad, [{ op: "evidence_board", start: 0, items: [{ media: "m1", at: 10 }, { media: "m2" }] }])).toThrow();
  expect(() => apply(bad, [{ op: "evidence_board", start: 0, items: [{ media: "m1", at: 30 }, { media: "m2", at: 20 }] }])).toThrow();
  expect(() => apply(bad, [{ op: "evidence_board", start: 0, end: 20, items: [{ media: "m1", at: 10 }, { media: "m2", at: 30 }] }])).toThrow();
});

test("an_evidence_board_keeps_the_old_frames_timing", () => {
  const p = boardProject(3);
  const result = apply(p, [
    {
      op: "evidence_board",
      start: 0,
      items: [
        { media: "m1", label: "accident?", frames: 60 },
        { media: "m2", label: "arson?", frames: 60 },
        { media: "m3", frames: 60 },
      ],
    },
  ]);
  // Same length as before; each photo centred in the middle of its frames.
  const report = result.results[0] as Record<string, unknown>;
  expect(report.end).toBe(60 * 3 + 30 * 2);
  expect(report.centred).toEqual([30, 120, 210]);
  expect(p.clips.length).toBe(7);
  expect(clipNamed(p, "Evidence board · photo 2").start).toBe(120 - 20);
  expect(clipNamed(p, "Evidence board · note 2").start).toBe(120 - 12);
  expect(issuesOf(p)).toEqual([]);
});

test("an_evidence_board_marks_each_photo_and_lands_a_shutter_on_it", () => {
  const p = boardProject(2);
  p.media.push(
    media({ id: "s1", name: "shutter-1.wav", path: "/s.wav", kind: "audio", duration: 0.17, markers: [{ time: 0.085, name: "hit" }] }),
  );
  // The cut's own shutter (with its flash) just before the first photo.
  p.clips.push(clip({ id: "cut", track: "a5", type: "audio", media: "s1", name: "Shutter", start: 97, duration: 5 }));
  const assets: Assets = { shutter: { media: "s1", hit: 0.085, volume_db: -12 } };
  const board = {
    op: "evidence_board",
    start: 96,
    end: 250,
    items: [
      { media: "m1", label: "Stripped mattress", at: 104 },
      { media: "m2", label: "Bagged bedding", at: 138 },
    ],
  };
  const result = applyWith(p, [structuredClone(board)], assets);
  // The first photo's shutter is the cut's (8 frames or less away); the second gets its own.
  expect((result.results[0] as Record<string, unknown>).shutters).toEqual([138]);
  const own = p.clips.filter((own) => own.name === BOARD_SHUTTER);
  expect(own.length).toBe(1);
  // Its click (0.085 s = 3 frames in) lands on the photo's frame.
  expect(own[0]!.start + 3).toBe(138);
  expect(own[0]!.track).not.toBe("a4");
  expect(frames(p, BOARD_MARKER)).toEqual([104, 138]);
  expect(p.markers![1]!.note).toBe("Bagged bedding");
  // Rebuilt, it replaces its own shutters and marks rather than doubling them.
  applyWith(p, [structuredClone(board)], assets);
  expect(p.clips.filter((own) => own.name === BOARD_SHUTTER).length).toBe(1);
  expect(p.markers!.length).toBe(2);
  // shutters: false places none.
  const quiet = boardProject(1);
  const none = applyWith(quiet, [{ op: "evidence_board", start: 0, shutters: false, items: [{ media: "m1", at: 20 }] }], assets);
  expect((none.results[0] as Record<string, unknown>).shutters).toEqual([]);
  expect(needs([{ op: "evidence_board", shutters: false }])).toEqual({ shutter: false });
});

test("a desktop whose first note is said as it starts opens on its windows, not zooming out of the footage first", () => {
  // Mom & Teen's notes came up 1–3 s after their words while the camera zoomed out of the player.
  const p = project("plan");
  p.media.push(media({ id: "room", name: "room.mp4", path: "/room.mp4", kind: "video", duration: 600, width: 1280, height: 720, has_audio: true }));
  p.media.push(media({ id: "next", name: "next.mp4", path: "/next.mp4", kind: "video", duration: 600, width: 1280, height: 720, has_audio: true }));
  p.media.push(media({ id: "wall", name: "wall", path: "/wall.png", kind: "image", duration: 30, width: 1344, height: 752 }));
  p.clips.push(clip({ id: "foot", track: "v1", start: 0, duration: 300, type: "video", media: "room", source_in: 10 }));
  p.clips.push(clip({ id: "after", track: "v1", start: 600, duration: 300, type: "video", media: "next", source_in: 50 }));
  const op = { op: "desktop", start: 300, end: 600, windows: [{ app: "notepad", at: 300, lines: ["Mom lay on the mattress"], line_at: [306] }] };
  const frames: Record<string, string> = {};
  needs([op], p).screens!.forEach(([app, w, h], index) => {
    p.media.push(media({ id: `f${index}`, name: app, path: `/${app}${index}.png`, kind: "image", duration: 30, width: w, height: h }));
    frames[frameKey(app, w, h)] = `f${index}`;
  });
  const result = applyWith(p, [op], { shutter: null, screen: { wallpaper: "wall", frames } }).results[0] as Record<string, unknown>;
  expect((result.camera as Record<string, unknown>).opens_from_footage).toBe(false);
  expect(result.lines_at).toEqual([308]);
  expect(p.clips.some((own) => own.name?.startsWith("Desktop · Video Player") === true)).toBe(false);
});

test("a_desktop_opens_from_the_footage_types_its_notes_and_ends_back_in_that_player_on_the_next_footage", () => {
  const p = project("plan");
  p.media.push(media({ id: "room", name: "room.mp4", path: "/room.mp4", kind: "video", duration: 600, width: 1280, height: 720, has_audio: true }));
  p.media.push(media({ id: "next", name: "next.mp4", path: "/next.mp4", kind: "video", duration: 600, width: 1280, height: 720, has_audio: true }));
  p.media.push(media({ id: "mug", name: "mug", path: "/mug.png", kind: "image", duration: 30, width: 634, height: 730 }));
  p.media.push(media({ id: "wall", name: "wall", path: "/wall.png", kind: "image", duration: 30, width: 1344, height: 752 }));
  p.clips.push(clip({ id: "foot", track: "v1", start: 0, duration: 300, type: "video", media: "room", source_in: 10 }));
  p.clips.push(clip({ id: "after", track: "v1", start: 600, duration: 300, type: "video", media: "next", source_in: 50 }));
  const op = {
    op: "desktop",
    start: 300,
    end: 600,
    windows: [
      { app: "photo_viewer", media: "mug", at: 330, label: "actual image" },
      { app: "notepad", at: 380, lines: ["Charged with murder", "Held without bail"], line_at: [400, 450] },
    ],
  };
  const sizes = needs([op], p).screens!;
  expect(sizes.map(([app]) => app).sort()).toEqual(["notepad", "photo_viewer", "video_player"]);
  const frames: Record<string, string> = {};
  sizes.forEach(([app, w, h], index) => {
    p.media.push(media({ id: `f${index}`, name: app, path: `/${app}${index}.png`, kind: "image", duration: 30, width: w, height: h }));
    frames[frameKey(app, w, h)] = `f${index}`;
  });
  // The tape before carries an uploader's logo top right (watermarks.ts found it).
  const logos = { room: [{ text: "Code Blue Cam logo", box: [0.88, 0.02, 0.97, 0.12] as [number, number, number, number] }] };
  const applied = applyWith(p, [op], { shutter: null, screen: { wallpaper: "wall", frames, marks: logos } });
  const result = applied.results[0] as Record<string, unknown>;
  const camera = result.camera as Record<string, unknown>;
  expect([camera.opens_from_footage, camera.ends_in_footage]).toEqual([true, true]);
  // It's blurred where the player plays that tape, moving with the camera; the next tape has none.
  const blurs = p.clips.filter((own) => own.name === "Desktop · Video Player · mark blur");
  expect(blurs.length).toBe(1);
  const blur = blurs[0]!;
  expect(blur.type === "adjustment" && blur.blur?.shape).toBe("rect");
  expect(blur.type === "adjustment" ? blur.blur?.purpose : undefined).toBe("logo");
  expect(new Set((blur.keyframes?.["blur.x"] ?? []).map((key) => Math.round(key.value))).size).toBeGreaterThan(2);
  expect((blur.keyframes?.["blur.width"] ?? []).length).toBeGreaterThan(0);
  // One Video Player: the footage before (10 s + 300 frames = 20 s), then, while it's off screen, the footage after, ending where it starts (50 s).
  const before = p.clips.find((own) => own.name === "Desktop · Video Player · room.mp4") as VideoClip;
  const after = p.clips.find((own) => own.name === "Desktop · Video Player · next.mp4") as VideoClip;
  expect(Math.round(before.source_in)).toBe(20);
  expect(Math.abs(after.source_in + ((after.duration / 30) * after.speed) - 50)).toBeLessThan(0.05);
  expect(after.start + after.duration).toBe(600);
  // The photo waits for the zoom out of the footage (hurried for it: it's due a second in), then pops in.
  expect(p.clips.find((own) => own.name === "Desktop · Photo Viewer · mug")!.start).toBeGreaterThanOrEqual(330);
  expect(p.clips.find((own) => own.name === "Desktop · Photo Viewer · mug")!.start).toBeLessThan(340);
  expect(result.lines_at).toEqual([400, 450]);
  // The notes type on, and the windows and lines are marked for their sounds.
  const notes = p.clips.filter((own) => own.name?.startsWith("Desktop · Notepad note") === true) as TextClip[];
  expect(notes.map((own) => own.text)).toEqual(["- Charged with murder", "- Held without bail"]);
  expect(notes[0]!.animation.preset).toBe("typewriter");
  const marks = (p.markers ?? []).map((marker) => `${marker.name}@${marker.frame}`);
  expect(marks).toContain("desktop line@450");
  // No window overlaps another.
  const windows = result.windows as { centre: [number, number]; width: number }[];
  expect(windows.length).toBe(3);
  // One camera over the whole screen: the wallpaper moves with it too (Oct 30), and always covers the frame, its edge never in view (Oct 29).
  const wall = p.clips.find((own) => own.name === "Desktop · wallpaper")!;
  expect((wall.keyframes?.x ?? []).length).toBeGreaterThan(1);
  if (wall.type !== "video") throw new Error("the wallpaper is a picture");
  const { width: W, height: H } = p.settings;
  const fitted = Math.min(W / 1344, H / 752);
  for (let frame = 0; frame < wall.duration; frame += 5) {
    const at = (key: "x" | "y" | "scale") => sample(wall.keyframes?.[key] ?? [], frame) ?? wall.transform[key];
    const [halfW, halfH] = [(1344 * fitted * at("scale")) / 2, (752 * fitted * at("scale")) / 2];
    expect(halfW - Math.abs(at("x"))).toBeGreaterThanOrEqual(W / 2 - 1);
    expect(halfH - Math.abs(at("y"))).toBeGreaterThanOrEqual(H / 2 - 1);
  }
  // The notes stay put in their Notepad on every frame, the camera zooming out of the footage and back into the next
  // (the team: "the text flies out when we zoom in or out or move around"): never off by a fraction of a pixel.
  const pad = p.clips.find((own) => own.name === "Desktop · Notepad")!;
  const at = (own: (typeof p.clips)[number], key: "x" | "y" | "scale", frame: number) => sample(own.keyframes?.[key] ?? [], frame - own.start) ?? (own as TextClip).transform[key];
  let drift = 0;
  for (const note of notes) {
    let first: [number, number] | null = null;
    for (let frame = note.start; frame < note.start + note.duration; frame++) {
      const scale = at(pad, "scale", frame);
      const local: [number, number] = [(at(note, "x", frame) - at(pad, "x", frame)) / scale, (at(note, "y", frame) - at(pad, "y", frame)) / scale];
      first ??= local;
      drift = Math.max(drift, Math.hypot(local[0] - first[0], local[1] - first[1]) * scale);
    }
  }
  expect(drift).toBeLessThan(0.1);
  // Only the keys the camera's curve needs.
  const keys = p.clips.filter((own) => own.name?.startsWith("Desktop ·") === true).reduce((sum, own) => sum + Object.values(own.keyframes ?? {}).reduce((n, list) => n + list.length, 0), 0);
  expect(keys).toBeLessThan(900);
  valid(p);
  // The same picture twice in one desktop is refused; the old picture graphics are retired.
  expect(() => applyWith(p, [{ ...op, windows: [op.windows[0], { ...op.windows[0], at: 400 }] }], { shutter: null, screen: { wallpaper: "wall", frames } })).toThrow(/two windows/);
  expect(() => applyWith(p, [{ op: "desktop_profile", start: 0, duration: 90, media: "mug", lines: ["x"] }], { shutter: null })).toThrow(/retired/);
});

test("desktop windows named together open at least a second apart", () => {
  // JJ: "dangerous to have two things appear at the same time when they are across the screen".
  const p = project("plan");
  p.media.push(media({ id: "room", name: "room.mp4", path: "/room.mp4", kind: "video", duration: 600, width: 1280, height: 720, has_audio: true }));
  p.media.push(media({ id: "mug", name: "mug", path: "/mug.png", kind: "image", duration: 30, width: 634, height: 730 }));
  p.media.push(media({ id: "home", name: "home", path: "/home.png", kind: "image", duration: 30, width: 1200, height: 800 }));
  p.media.push(media({ id: "wall", name: "wall", path: "/wall.png", kind: "image", duration: 30, width: 1344, height: 752 }));
  p.clips.push(clip({ id: "foot", track: "v1", start: 0, duration: 300, type: "video", media: "room", source_in: 10 }));
  const op = {
    op: "desktop",
    start: 300,
    end: 600,
    windows: [
      { app: "photo_viewer", media: "mug", at: 310 },
      { app: "photo_viewer", media: "home", at: 312 },
      { app: "notepad", at: 315, lines: ["Charged with murder"] },
    ],
  };
  const frames: Record<string, string> = {};
  needs([op], p).screens!.forEach(([app, w, h], index) => {
    p.media.push(media({ id: `f${index}`, name: app, path: `/${app}${index}.png`, kind: "image", duration: 30, width: w, height: h }));
    frames[frameKey(app, w, h)] = `f${index}`;
  });
  applyWith(p, [op], { shutter: null, screen: { wallpaper: "wall", frames } });
  const opens = ["Desktop · Photo Viewer · mug", "Desktop · Photo Viewer · home", "Desktop · Notepad"].map((name) => p.clips.find((own) => own.name === name)!.start);
  expect(opens[1]! - opens[0]!).toBeGreaterThanOrEqual(30);
  expect(opens[2]! - opens[1]!).toBeGreaterThanOrEqual(30);
  valid(p);
});

test("review_notes_on_screen_are_flagged", () => {
  const p = project("plan");
  apply(p, [
    { op: "add", clip: { type: "solid", track: "v1", start: 0, duration: 60, fill: [0, 0, 0, 1] } },
    { op: "add", clip: { type: "text", track: "new", start: 0, duration: 30, text: "Go to the [unclear]" } },
    { op: "add", clip: { type: "text", track: "new", start: 30, duration: 30, text: "Go to the store" } },
  ]);
  const issues = issuesOf(p);
  expect(issues.length).toBe(1);
  expect(issues[0]!.kind).toBe("placeholder_text");
});

test("transitions_are_built_the_house_way", () => {
  const p = project("plan");
  apply(p, [
    { op: "add", clip: { type: "solid", track: "v1", start: 0, duration: 300, fill: [0, 0, 0, 1] } },
    { op: "transition", kind: "open" },
    { op: "transition", kind: "dip", at: 100 },
    { op: "transition", kind: "drop", at: 200 },
    { op: "transition", kind: "flash", at: 2 },
  ]);
  const named = (name: string) => clipNamed(p, name);
  expect([named("Opening dip").start, named("Opening dip").duration]).toEqual([0, 15]);
  expect([named("Dip").start, named("Dip").duration]).toEqual([94, 12]);
  expect(named("Dip").keyframes!.opacity!.length).toBe(3);
  expect([named("Drop").start, named("Drop").duration]).toEqual([197, 6]);
  // Cut off at the start of the video.
  expect([named("Flash").start, named("Flash").duration]).toEqual([0, 5]);
  expect(() => apply(p, [{ op: "transition", kind: "dip" }])).toThrow();
});

test("a_style_s_own_transition_is_built_and_heard_but_never_called_repetitive", () => {
  const p = project("plan");
  const plan: unknown[] = [{ op: "add", clip: { type: "solid", track: "v1", start: 0, duration: 3000, fill: [0, 0, 0, 1] } }];
  for (let index = 0; index < 6; index++) plan.push({ op: "transition", kind: index % 2 === 0 ? "light_leak" : "burn", at: 100 + index * 200 });
  apply(p, plan);
  const leak = clipNamed(p, "Light leak");
  expect([leak.start, leak.duration, leak.type]).toEqual([92, 16, "adjustment"]);
  expect(Object.keys(leak.keyframes!)).toEqual(["exposure", "leak", "leak_x"]);
  expect(Math.max(...leak.keyframes!.leak!.map((key) => key.value))).toBe(3.2);
  const burn = clipNamed(p, "Bridge flash");
  expect([burn.start, burn.duration]).toEqual([294, 12]);
  expect(burn.keyframes!.exposure![1]).toMatchObject({ frame: 6, value: 2.6 });
  // On every bridge on purpose; but each one is heard.
  expect(kinds(p, "repetitive_transitions")).toEqual([]);
  expect(kinds(p, "silent_transition").length).toBe(6);
});

test("capitals_and_a_still_light_leak_survive_a_plan", () => {
  const p = project("plan");
  apply(p, [
    { op: "add", clip: { type: "solid", track: "v1", start: 0, duration: 60, fill: [0, 0, 0, 1] } },
    { op: "add", clip: { type: "text", track: "new", name: "Words", start: 0, duration: 60, text: "Is that clear?", style: { uppercase: true } } },
    { op: "add", clip: { type: "adjustment", track: "new", name: "Glow", start: 0, duration: 60, grade: { leak: 0.8, leak_x: -1 } } },
  ]);
  const words = clipNamed(p, "Words");
  expect(words.type === "text" && words.style.uppercase).toBe(true);
  const glow = clipNamed(p, "Glow");
  expect(glow.type === "adjustment" && [glow.grade.leak, glow.grade.leak_x]).toEqual([0.8, -1]);
});

test("words_go_above_every_blur_and_any_left_under_one_are_flagged", () => {
  const p = project("plan");
  apply(p, [
    { op: "add", clip: { type: "solid", track: "v1", start: 0, duration: 90, fill: [0.5, 0.5, 0.5, 1] } },
    { op: "add", clip: { type: "text", track: "new", name: "Tag", start: 0, duration: 60, text: "TERMINATION INTERVIEW", style: { size: 30 }, transform: { x: 0, y: -450 } } },
    { op: "add", clip: { type: "text", track: "new", name: "Clear", start: 0, duration: 60, text: "Elsewhere", transform: { x: 0, y: 400 } } },
    // A monitor's redaction on a track above both, over the first only.
    { op: "add", clip: { type: "adjustment", track: "new", name: "Redaction", start: 0, duration: 90, blur: { radius: 45, x: 450, y: -450, width: 1100, height: 180 } } },
  ]);
  // The plan puts every word above the blur, wherever the blur's box is.
  expect(kinds(p, "text_under_blur")).toEqual([]);
  const level = (name: string) => p.tracks.findIndex((track) => track.id === clipNamed(p, name).track);
  expect(level("Tag")).toBeGreaterThan(level("Redaction"));
  expect(level("Clear")).toBeGreaterThan(level("Redaction"));
  // A blur put over words some other way is flagged, box or not.
  const words = clipNamed(p, "Clear");
  const blur = clipNamed(p, "Redaction");
  [words.track, blur.track] = [blur.track, words.track];
  expect(kinds(p, "text_under_blur").map((issue) => issue.clip)).toEqual([words.id]);
});

test("a courtroom video's small callouts and tags are flagged; subtitles and other styles aren't", () => {
  const p = project("plan");
  apply(p, [
    { op: "add", clip: { type: "solid", track: "v1", start: 0, duration: 90, fill: [0.5, 0.5, 0.5, 1] } },
    { op: "add", clip: { type: "text", track: "new", name: "Reaction • Oath", start: 0, duration: 60, text: "*UNDER OATH*", style: { size: 44 } } },
    { op: "add", clip: { type: "text", track: "new", name: "Name • Joshua", start: 0, duration: 60, text: "JOSHUA MCCLUSKEY", style: { size: 64 } } },
    { op: "add", clip: { type: "text", track: "new", name: "Subtitle", start: 0, duration: 60, text: "Unintentionally, sir.", style: { size: 48 } } },
  ]);
  expect(kinds(p, "small_text")).toEqual([]);
  p.style = "courtroom";
  expect(kinds(p, "small_text").map((issue) => [issue.text, issue.size])).toEqual([["*UNDER OATH*", 44]]);
});

test("a line subtitled under a second of black is flagged; a fade to black and a line after it aren't", () => {
  const p = project("plan");
  apply(p, [
    { op: "add", clip: { type: "solid", track: "new", name: "One second of black", start: 100, duration: 30, fill: [0, 0, 0, 1] } },
    { op: "add", clip: { type: "solid", track: "new", name: "Dip", start: 200, duration: 30, fill: [0, 0, 0, 1], keyframes: { opacity: [{ frame: 0, value: 0 }, { frame: 29, value: 1 }] } } },
    { op: "add", clip: { type: "text", track: "new", name: "Subtitle (teaser)", start: 103, duration: 27, text: "Stephanie, here's the situation." } },
    { op: "add", clip: { type: "text", track: "new", name: "Subtitle", start: 205, duration: 20, text: "Fading out." } },
    { op: "add", clip: { type: "text", track: "new", name: "Subtitle", start: 127, duration: 40, text: "After it." } },
  ]);
  expect(kinds(p, "line_under_black").map((issue) => [issue.text, issue.start, issue.end])).toEqual([["Stephanie, here's the situation.", 103, 130]]);
});

test("a_compilation_title_card_frames_its_photos_in_two_rows_around_the_title", () => {
  const p = project("plan");
  for (let index = 1; index <= 5; index++) {
    // Portraits and landscapes alike: each cropped to the same box.
    const [width, height] = index % 2 === 0 ? [800, 1200] : [1920, 1080];
    p.media.push(media({ id: `m${index}`, name: "photo", path: `/p${index}.jpg`, kind: "image", duration: 30, width, height }));
  }
  apply(p, [{ op: "title_collage", title: "When cocky attorneys taunted judges…", photos: ["m1", "m2", "m3", "m4", "m5"], start: 0, end: 150 }]);
  const photos = p.clips.filter((clip) => (clip.name ?? "").startsWith("Title card · photo"));
  expect(photos.length).toBe(5);
  const ys = photos.map((clip) => (clip.type === "video" ? Math.round(clip.transform.y) : 0));
  expect(ys.filter((y) => y < 0).length).toBe(3);
  expect(ys.filter((y) => y > 0).length).toBe(2);
  for (const clip of photos) {
    if (clip.type !== "video") continue;
    expect(clip.frame).toBeTruthy();
    // Every photo shows the same box: its width at full scale is ~25% of the frame.
    const own = p.media.find((one) => one.id === clip.media)!;
    const fit = Math.min(1920 / own.width, 1080 / own.height);
    const shown = own.width * fit * clip.transform.scale * (1 - clip.crop!.left - clip.crop!.right);
    expect(Math.abs(shown - 0.245 * 1920)).toBeLessThan(1);
  }
  const title = clipNamed(p, "Title card · title");
  expect(title.type === "text" && title.style.uppercase).toBe(true);
  expect(() => apply(p, [{ op: "title_collage", title: "When…", photos: ["m1"], start: 0, end: 150 }])).toThrow("2 to 6");
});

test("unresolved_reference_and_bad_final_state_fail", () => {
  const p = project("plan");
  expect(() => apply(p, [{ op: "delete", select: { ids: [{ $ref: "missing" }] } }])).toThrow(
    "operation 1: unknown reference missing; use an earlier operation's alias; nothing saved",
  );
  expect(() => apply(p, [{ op: "add", clip: { type: "solid", start: 0, duration: 0, fill: [0, 0, 0, 1] } }])).toThrow(
    "final plan is invalid",
  );
});

// Nov 9, Marc's edit: ten plans refused in 75 seconds, each naming one more pair of subtitles overlapping on V19.
test("a plan refused for overlapping clips names every overlap at once", () => {
  const p = project("plan");
  // The subtitles' track: clips left overlapping anywhere else go onto a track of their own.
  const subtitles = p.tracks.find((one) => one.kind === "video")!;
  subtitles.subtitles = true;
  const track = subtitles.id;
  for (let index = 0; index < 4; index++) p.clips.push(clip({ id: `s${index}`, type: "text", track, start: index * 30, duration: 30, text: `line ${index}` }));
  valid(p);
  // Every subtitle made ten frames longer: three overlaps, all said.
  const longer = [{ op: "update", select: { ids: ["s0", "s1", "s2", "s3"] }, patch: { duration: 40 } }];
  expect(() => apply(structuredClone(p), longer)).toThrow(
    "final plan is invalid: clips s0 and s1 overlap on track V1 (3 overlaps in all, as [start,end) frames: s0 [0,40) and s1 [30,70) on V1; s1 [30,70) and s2 [60,100) on V1; s2 [60,100) and s3 [90,130) on V1. Fix every one in the next plan); nothing saved",
  );
  // One overlap is said as it always was.
  expect(() => apply(structuredClone(p), [{ op: "update", select: { ids: ["s0"] }, patch: { duration: 40 } }])).toThrow("final plan is invalid: clips s0 and s1 overlap on track V1; nothing saved");
});

test("rejected_plan_leaves_disk_revision_and_events_untouched", async () => {
  const { store, home, cleanup } = fixtureHome("plan-rejected");
  try {
    const live = store.create("atomic", { width: 1920, height: 1080, fps: 30 });
    const id = live.project.id;
    const events: unknown[] = [];
    store.subscribe((event) => events.push(event));
    const before = await Bun.file(`${home}/projects/${id}.json`).text();
    let error = "";
    try {
      await store.update(id, "test", (project) =>
        apply(project, [
          { op: "add", clip: { type: "solid", start: 0, duration: 30, fill: [0, 0, 0, 1] } },
          { op: "update", select: { track: 4 }, patch: { duration: 60 } },
        ]),
      );
    } catch (failed) {
      error = (failed as Error).message;
    }
    expect(error).toBe("operation 2: select: invalid type: integer `4`, expected a string; nothing saved");
    expect(store.get(id)!.rev).toBe(live.rev);
    expect(events).toEqual([]);
    expect(await Bun.file(`${home}/projects/${id}.json`).text()).toBe(before);
  } finally {
    cleanup();
  }
});

test("one_plan_commits_once_and_stale_retry_cannot_duplicate_it", async () => {
  const { store, cleanup } = fixtureHome("plan-retry");
  try {
    const live = store.create("atomic", { width: 1920, height: 1080, fps: 30 });
    const events: unknown[] = [];
    store.subscribe((event) => events.push(event));
    const project = structuredClone(live.project) as Project;
    apply(project, [
      { op: "add", clip: { type: "solid", start: 0, duration: 30, fill: [0, 0, 0, 1] } },
      { op: "add", clip: { type: "solid", start: 30, duration: 30, fill: [0, 0, 0, 1] } },
    ]);
    const saved = await store.replace(project.id, live.rev, structuredClone(project), "test");
    expect(saved.rev).toBe(live.rev + 1);
    expect(events.length).toBe(1);
    let kind = "";
    try {
      await store.replace(project.id, live.rev, structuredClone(project), "test");
    } catch (error) {
      kind = (error as { kind: string }).kind;
    }
    expect(kind).toBe("conflict");
    expect(store.get(project.id)!.project.clips.length).toBe(2);
  } finally {
    cleanup();
  }
});

test("the_reference_effects_build_valid_clips", () => {
  const p = project("plan");
  p.media.push(media({ id: "room", name: "room.mp4", path: "/room.mp4", kind: "video", duration: 600, width: 1280, height: 720, has_audio: true }));
  p.media.push(media({ id: "mug", name: "mug", path: "/mug.png", kind: "image", duration: 30, width: 634, height: 730 }));
  p.clips.push(clip({ id: "foot", track: "v1", start: 0, duration: 900, type: "video", media: "room", source_in: 10 }));
  p.clips.push(clip({ id: "sub", track: "v2", start: 620, duration: 60, type: "text", name: "Subtitle · Caller", text: "We're really concerned about him" }));
  const viewer = { op: "file_viewer", media: "mug", start: 500, end: 600, x: 300, y: -200, name: "Larry Scott" };
  const [, w, h] = needs([viewer], p).screens![0]!;
  p.media.push(media({ id: "fv", name: "fv", path: "/graphics/fv.png", kind: "image", duration: 30, width: w, height: h }));
  const applied = applyWith(
    p,
    [
      { op: "film_look", start: 0, end: 120, tag: "actual photo", soft_edges: true },
      { op: "red_quote", text: "Nobody's seen her", start: 150, end: 260, face: [-200, 100] },
      { op: "annotate", start: 300, end: 450, tag: "actual photo", notes: [{ text: "excess blood", at: 320, point: [0, 50] }, { text: "signs of trauma", at: 360, point: [100, 150] }] },
      viewer,
      { op: "call", start: 600, end: 720, color: "blue" },
    ],
    { shutter: null, screen: { wallpaper: "fv", frames: { [frameKey("file_viewer", w, h)]: "fv" } } },
  );
  expect(applied.results.length).toBe(5);
  expect(p.clips.some((own) => own.type === "text" && own.text === "[ACTUAL PHOTO]")).toBe(true);
  // The film look's grain and scan lines survive the clip reader.
  const look = p.clips.find((own) => own.name === "Film look");
  expect(look?.type === "adjustment" && (look.grade.grain ?? 0) > 0 && (look.grade.scanlines ?? 0) > 0).toBe(true);
  expect(p.clips.some((own) => own.type === "text" && own.text === "“Nobody's seen her”")).toBe(true);
  expect(p.clips.some((own) => own.type === "text" && own.text === "LARRY SCOTT")).toBe(true);
  expect(p.clips.some((own) => own.type === "waveform")).toBe(true);
  expect(p.clips.find((own) => own.id === "sub")!.name).toBe("Call words");
  valid(p);
});

test("a left-aligned text reworded keeps its left edge (a Notepad line never grows over its window's edge)", () => {
  const p = project("plan");
  apply(p, [
    {
      op: "add",
      as: "note",
      clip: {
        type: "text", track: "v1", start: 0, duration: 60, text: "- Nothing more?",
        style: { font: "Geist", weight: 400, size: 40, color: [1, 1, 1, 1], line_height: 1.4, align: "left" },
        transform: { x: 100, y: 0, scale: 0.5, rotation: 0 },
        keyframes: { x: [{ frame: 0, value: 100, ease: "linear" }], scale: [{ frame: 0, value: 0.5, ease: "linear" }] },
      },
    },
  ]);
  const id = p.clips[0]!.id;
  const width = (text: string) => native().textBlock(text, 40, 400, 1.4)[0];
  const left = (own: TextClip) => own.transform.x - (width(own.text) / 2) * own.transform.scale;
  const before = left(p.clips[0] as TextClip);
  apply(p, [{ op: "update", select: { ids: [id] }, patch: { text: "- Nothing more to add?" } }]);
  const after = p.clips[0] as TextClip;
  expect(Math.abs(left(after) - before)).toBeLessThan(0.01);
  expect(after.keyframes!.x![0]!.value).toBeCloseTo(after.transform.x, 3);
});

test("a courtroom video's subtitle whose words aren't white is flagged", () => {
  const p = project("plan");
  apply(p, [
    { op: "add", clip: { type: "text", track: "new", name: "Subtitle · Judge", start: 0, duration: 60, text: "Sit down.", style: { size: 48 } } },
    { op: "add", clip: { type: "text", track: "new", name: "Subtitle · Trooper", start: 60, duration: 60, text: "Yes, sir.", style: { size: 48, color: [0.4, 0.6, 1, 1] } } },
    { op: "add", clip: { type: "text", track: "new", name: "Reaction • Oath", start: 0, duration: 60, text: "*UNDER OATH*", style: { size: 64, color: [1, 0.2, 0.2, 1] } } },
  ]);
  // Unlabelled, it's a Repack-style line whose words carry its colour; in a courtroom video they're white.
  expect(kinds(p, "subtitle_coloured")).toEqual([]);
  p.style = "courtroom";
  expect(kinds(p, "subtitle_coloured").map((issue) => issue.text)).toEqual(["Yes, sir."]);
});

test("an actual-image label over a window is flagged; over a full-frame picture it isn't", () => {
  const p = project("plan");
  apply(p, [
    { op: "add", clip: { type: "solid", track: "new", name: "Desktop · Photo Viewer", start: 0, duration: 90, fill: [0.2, 0.2, 0.2, 1] } },
    { op: "add", clip: { type: "text", track: "new", name: "Tag", start: 10, duration: 60, text: "(actual image)", style: { size: 30 } } },
    { op: "add", clip: { type: "text", track: "new", name: "Tag 2", start: 200, duration: 60, text: "[ACTUAL PHOTO]", style: { size: 30 } } },
  ]);
  expect(kinds(p, "actual_label_in_window").map((issue) => issue.text)).toEqual(["(actual image)"]);
});

test("a dissolve fades the incoming shot's lead-in over the outgoing one, and the shot carries on from the same frame", () => {
  const p = project("plan");
  p.media.push(media({ id: "a", name: "A", path: "/a.mp4", kind: "video", duration: 60, width: 1920, height: 1080 }), media({ id: "b", name: "B", path: "/b.mp4", kind: "video", duration: 60, width: 1920, height: 1080 }));
  apply(p, [
    { op: "add", clip: { type: "video", media: "a", track: "v1", start: 0, duration: 100, source_in: 5 } },
    { op: "add", clip: { id: "in", type: "video", media: "b", track: "v1", start: 100, duration: 100, source_in: 10, speed: 0.8 } },
    { op: "transition", kind: "dissolve", at: 100 },
  ]);
  const lead = p.clips.find((c) => (c.name ?? "").startsWith("Dissolve"))!;
  expect(lead).toMatchObject({ start: 88, duration: 12, fade_in: 12, media: "b" });
  expect((lead as VideoClip).source_in).toBeCloseTo(10 - (12 / 30) * 0.8);
  expect(() => apply(p, [{ op: "transition", kind: "dissolve", at: 0 }])).toThrow();
});

test("a plan never plays a clip past the end of its media (the export failed reading past a 2.8 s smoothed render)", () => {
  const p = project();
  p.media.push(media({ id: "short", name: "short.mp4", path: "/short.mp4", kind: "video", duration: 2.766667 }));
  p.clips.push(clip({ id: "late", track: "v1", start: 0, duration: 75, type: "video", media: "short", source_in: 0 }));
  // source_in in the original's clock, on a clip since swapped onto its short render.
  expect(() => apply(p, [{ op: "update", select: { ids: ["late"] }, patch: { source_in: 60 } }])).toThrow(
    "final plan is invalid: late: short runs out at 2.77 s; from 60.00 s it needs 2.50 s of it (source_in is in seconds of this media, from its start); nothing saved",
  );
  // Inside the file: fine.
  apply(p, [{ op: "update", select: { ids: ["late"] }, patch: { source_in: 0.2 } }]);
  // A coded effect's render lengthened past its window.duration: said what it is and what to change.
  p.media.push(media({ id: "fx", name: "title-card", path: "/fx.mp4", kind: "video", duration: 3.633333, effect: "title-card" }));
  p.clips.push(clip({ id: "card", track: "v1", start: 200, duration: 100, type: "video", media: "fx", source_in: 0 }));
  expect(() => apply(p, [{ op: "update", select: { ids: ["card"] }, patch: { duration: 114 } }])).toThrow(
    "final plan is invalid: card: fx runs out at 3.63 s; from 0.00 s it needs 3.80 s of it (fx is effect title-card's render, as long as its window.duration: lengthen that in its code, or keep the clip to 3.63 s); nothing saved",
  );
});

test("two pop-ups opening together are flagged; a second apart they aren't", () => {
  // The team: "not animate together in".
  const p = project("pops");
  p.media.push(media({ id: "f", name: "frame", path: "/f.png", kind: "image", duration: 30, width: 800, height: 600 }));
  p.clips.push(clip({ id: "a", track: "v2", start: 100, duration: 90, type: "video", media: "f", name: "File Viewer" }));
  p.clips.push(clip({ id: "b", track: "v3", start: 108, duration: 90, type: "video", media: "f", name: "File Viewer" }));
  p.clips.push(clip({ id: "c", track: "v2", start: 300, duration: 90, type: "video", media: "f", name: "File Viewer" }));
  const together = (audit(p).issues as { kind: string; clips?: string[] }[]).filter((issue) => issue.kind === "popups_together");
  expect(together.map((issue) => issue.clips)).toEqual([["a", "b"]]);
});

test("a_tall_file_viewer_stays_on_screen", async () => {
  // Loop 7's holdout: a portrait photo's window at y -194 ran its title strip ~95 px off the top.
  const { fileViewerSize } = await import("../src/looks.ts");
  const p = project("plan");
  p.media.push(media({ id: "tall", name: "tall", path: "/tall.png", kind: "image", duration: 30, width: 1076, height: 1766 }));
  const viewer = { op: "file_viewer", media: "tall", start: 0, end: 120, x: 345.6, y: -194.4, width: 0.3, name: "Christian" };
  const [, w, h] = needs([viewer], p).screens![0]!;
  p.media.push(media({ id: "fv", name: "fv", path: "/graphics/fv.png", kind: "image", duration: 30, width: w, height: h }));
  applyWith(p, [viewer], { shutter: null, screen: { wallpaper: "fv", frames: { [frameKey("file_viewer", w, h)]: "fv" } } });
  const window = p.clips.find((own) => own.name === "File Viewer")!;
  const size = fileViewerSize(p, p.media[0]!, 0.3);
  const ys = window.keyframes!.y!.map((key) => key.value);
  expect(Math.min(...ys) - size.h / 2).toBeGreaterThanOrEqual(-540);
  expect(Math.max(...ys) + size.h / 2).toBeLessThanOrEqual(540);
});

test("a_box_blur_over_a_card_sliding_in_moves_with_it_and_stops_at_its_edges", () => {
  // N3on v3: the stream chat's blur sat still while its card slid up and drifted.
  const p = project("plan");
  p.media.push(media({ id: "m1", name: "stream", path: "/s.png", kind: "image", duration: 10, width: 1000, height: 1000, has_audio: false }));
  apply(p, [
    {
      op: "add",
      as: "card",
      clip: {
        type: "video", track: "v1", start: 0, duration: 120, media: "m1", transform: { x: 0, y: 0, scale: 0.5 },
        keyframes: { y: [{ frame: 0, value: 700 }, { frame: 24, value: 0 }] },
      },
    },
  ]);
  const card = p.clips[0]!.id;
  // 540 px square at rest (1080 tall × 0.5); the box hangs 80 px off its left side.
  const result = apply(p, [
    { op: "add", clip: { type: "adjustment", track: "new", start: 0, duration: 120, blur: { radius: 30, x: -250, y: 200, width: 200, height: 200, feather: 20, shape: "rect" } } },
  ]);
  const blur = p.clips.find((one) => one.type === "adjustment")!;
  expect(result.bound).toEqual([blur.id]);
  expect(blur.parent).toBe(card);
  expect(blur.type === "adjustment" && blur.blur).toMatchObject({ x: -210, y: 185, width: 120, height: 170, feather: 4 });
  valid(p);
  // A parent given by hand is kept, and the box is still cut to it (N3on: the agent set it, the box spilled).
  apply(p, [{ op: "add", clip: { type: "adjustment", track: "new", start: 0, duration: 120, parent: card, blur: { radius: 30, x: 250, y: 0, width: 200, height: 100 } } }]);
  const own = p.clips.filter((one) => one.type === "adjustment").at(-1)!;
  expect(own.parent).toBe(card);
  expect(own.type === "adjustment" && own.blur).toMatchObject({ x: 210, width: 120, height: 100 });
  // Over a picture that stays put, a blur stays as it was put.
  const still = project("plan");
  still.media.push(media({ id: "m1", name: "stream", path: "/s.png", kind: "image", duration: 10, width: 1000, height: 1000, has_audio: false }));
  apply(still, [{ op: "add", clip: { type: "video", track: "v1", start: 0, duration: 120, media: "m1", transform: { x: 0, y: 0, scale: 0.5 } } }]);
  const none = apply(still, [{ op: "add", clip: { type: "adjustment", track: "new", start: 0, duration: 120, blur: { radius: 30, x: -250, y: 200, width: 200, height: 200 } } }]);
  expect(none.bound).toEqual([]);
  expect(still.clips.find((one) => one.type === "adjustment")!.parent).toBeUndefined();
});

test("horror's desktop shows what the story's people saw: a page in Internet Explorer, an email, a chat, a forum and a dialog box", () => {
  // The horror Doc of Nov 8, Animation 1: "retro Internet Explorer window opening his blog post… slow scroll",
  // "retro email window (Outlook Express style), new message from 'Jonathan'", "messenger window, typewriter messages
  // one by one", "retro forum window", "Windows XP dialog box: 'Message blocked'".
  const p = project("plan");
  p.style = "horror";
  p.media.push(media({ id: "page", name: "blog.png", path: "/blog.png", kind: "image", duration: 30, width: 1920, height: 4200 }));
  p.media.push(media({ id: "scroll", name: "Scroll · page.mp4", path: "/scroll.mp4", kind: "video", duration: 15, width: 1280, height: 800, has_audio: false }));
  p.media.push(media({ id: "wall", name: "wall", path: "/wall.png", kind: "image", duration: 30, width: 1344, height: 752 }));
  const op = {
    op: "desktop",
    start: 0,
    end: 900,
    open: false,
    windows: [
      { app: "browser", media: "page", url: "https://note.com/crisp_ibis3548/n/n6157a5766807", at: 0 },
      { app: "email", at: 120, lines: ["From: Jonathan", "Subject: Modeling gig", "It's actually an adult video."] },
      { app: "messenger", at: 300, lines: ["Reference: It's true.", "Reference: The videos go overseas."] },
      { app: "forum", at: 480, lines: ["anon123: found her name"] },
      { app: "dialog", at: 660, lines: ["Message blocked"] },
    ],
  };
  const sizes = needs([op], p).screens!;
  expect(sizes.map(([app]) => app).sort()).toEqual(["browser", "dialog", "email", "forum", "messenger"]);
  const frames: Record<string, string> = {};
  sizes.forEach(([app, w, h], index) => {
    p.media.push(media({ id: `f${index}`, name: app, path: `/${app}${index}.png`, kind: "image", duration: 30, width: w, height: h }));
    frames[frameKey(app, w, h)] = `f${index}`;
  });
  const result = applyWith(p, [structuredClone(op)], { shutter: null, screen: { wallpaper: "wall", frames } }).results[0] as Record<string, unknown>;
  const named = (prefix: string) => p.clips.filter((own) => own.name?.startsWith(`Desktop · ${prefix}`) === true);
  // The page from its top, cut at the window's bottom; its address in the bar.
  const page = named("Internet Explorer · blog.png")[0] as VideoClip;
  expect(page.crop?.top).toBe(0);
  expect(page.crop?.bottom ?? 0).toBeGreaterThan(0.5);
  expect((named("Internet Explorer address")[0] as TextClip).text).toBe("https://note.com/crisp_ibis3548/n/n6157a5766807");
  // The email's header in bold, its words flush (no Notepad dashes), typed on.
  const email = named("Email line") as TextClip[];
  expect(email.map((own) => own.text)).toEqual(["From: Jonathan", "Subject: Modeling gig", "It's actually an adult video."]);
  expect(email.map((own) => own.style.weight)).toEqual([700, 700, 400]);
  expect(email[0]!.animation.preset).toBe("typewriter");
  expect((named("Messenger line") as TextClip[]).map((own) => own.text)).toEqual(["Reference: It's true.", "Reference: The videos go overseas."]);
  expect((named("Forum line")[0] as TextClip).text).toBe("anon123: found her name");
  expect((named("Dialog line")[0] as TextClip).text).toBe("Message blocked");
  expect((result.windows as unknown[]).length).toBe(5);

  // A scrolling page (its video made by horror_look.scrollingPages) is paced to the window: 15 s over its 30 s.
  const q = project("plan");
  q.style = "horror";
  q.media.push(...p.media);
  const scrolling = { op: "desktop", start: 0, end: 900, open: false, windows: [{ app: "browser", media: "scroll", scroll: true, at: 0 }] };
  const qFrames: Record<string, string> = {};
  needs([scrolling], q).screens!.forEach(([app, w, h], index) => {
    q.media.push(media({ id: `g${index}`, name: app, path: `/${app}g${index}.png`, kind: "image", duration: 30, width: w, height: h }));
    qFrames[frameKey(app, w, h)] = `g${index}`;
  });
  applyWith(q, [scrolling], { shutter: null, screen: { wallpaper: "wall", frames: qFrames } });
  const scrolled = q.clips.find((own) => own.name === "Desktop · Internet Explorer · Scroll · page.mp4") as VideoClip;
  expect(scrolled.speed).toBeCloseTo(0.5, 2);
  // A first window a few frames in opens with the desktop: no bare wallpaper flashing (Nov 9, 21:21: at start + 3).
  const r = project("plan");
  r.style = "horror";
  r.media.push(...q.media);
  applyWith(r, [{ ...scrolling, start: 100, end: 1000, windows: [{ app: "browser", media: "scroll", scroll: true, at: 103 }] }], { shutter: null, screen: { wallpaper: "wall", frames: qFrames } });
  expect(r.clips.find((own) => own.name === "Desktop · Internet Explorer · Scroll · page.mp4")!.start).toBe(100);
  // A window the plan got wrong says so, not that the desktop's pictures weren't prepared (its sizes never asked for).
  const wide = { ...op, windows: [{ app: "forum", at: 0, lines: ["a: b"], width: 0.7 }] };
  expect(needs([wide], p).screens).toBeUndefined();
  expect(() => applyWith(project("plan"), [wide], { shutter: null })).toThrow(/width is a share of the frame's width/);
  // A dialog takes one or two lines; an email at most eight.
  expect(() => needs([{ ...op, windows: [{ app: "dialog", lines: [] }] }], p)).not.toThrow();
  expect(() => applyWith(project("plan"), [{ op: "desktop", start: 0, end: 300, windows: [{ app: "dialog", lines: ["a", "b", "c"] }] }], { shutter: null, screen: { wallpaper: "wall", frames } })).toThrow(/1 or 2 lines/);
});

// Dec 5, #77: every plan packed the whole edit down, so the B-roll the agent had just read on one track was on another
// by its next call, and blurs aimed at that track landed on key lines; a parented blur given no track went onto V2,
// under the B-roll it was for.
test("a_plan_moves_only_what_it_placed_and_a_parented_blur_lands_just_above_its_shot", () => {
  const p = project("plan");
  p.media.push(media({ id: "m1", name: "footage", path: "/f.mp4", kind: "video", duration: 600, width: 1920, height: 1080, has_audio: false }));
  const [v1, v2, v3] = p.tracks.filter((track) => track.kind === "video").map((track) => track.id) as [string, string, string];
  // The footage on V1, a title on V2 early on, the B-roll on V3 later, over a stretch of V2 that's empty: as read.
  p.clips.push(
    clip({ id: "story", type: "video", track: v1, start: 0, duration: 300, media: "m1" }),
    clip({ id: "title", type: "solid", track: v2, start: 0, duration: 30, fill: [0, 0, 0, 1] }),
    clip({ id: "roll", type: "video", track: v3, start: 100, duration: 90, media: "m1" }),
  );
  // A plan about something else leaves the B-roll on the track the agent read it on (it used to pack it down onto V2).
  apply(p, [{ op: "add", clip: { type: "solid", track: "new", start: 400, duration: 10, fill: [1, 1, 1, 1], name: "Elsewhere" } }]);
  expect(clipNamed(p, "Elsewhere").track).toBe(v2);
  expect(p.clips.find((one) => one.id === "roll")!.track).toBe(v3);
  // A blur parented to the B-roll, given no track: just above V3 (a new track there, the next one being taken), not V2.
  p.clips.push(clip({ id: "text", type: "solid", track: "v9", start: 100, duration: 90, fill: [1, 1, 1, 1] }));
  p.tracks.push({ id: "v9", kind: "video", hidden: false, muted: false, locked: false });
  apply(p, [{ op: "add", clip: { type: "adjustment", start: 110, duration: 40, parent: "roll", name: "Blur", blur: { radius: 30, x: 0, y: 0, width: 200, height: 100 } } }]);
  const order = p.tracks.map((track) => track.id);
  const blur = clipNamed(p, "Blur").track;
  expect(order.indexOf(blur)).toBe(order.indexOf(v3) + 1);
  expect(order.indexOf(blur)).toBeLessThan(order.indexOf("v9"));
  expect(p.clips.find((one) => one.id === "roll")!.track).toBe(v3);
  valid(p);
});
