// The edit-core helpers in TS (project.ts), with edit-core's own tests
// (model.rs, eval.rs, sections.rs) and the edit primitives'.

import { expect, test } from "bun:test";

import type { Clip, Ease, Keyframe, Media, Project } from "../src/model.ts";
import {
  addTrack,
  clipEnd,
  clipOf,
  ease,
  freshId,
  inOut,
  insertTime,
  isSoundEffect,
  marksCut,
  merge,
  mergeClip,
  muteGain,
  newProject,
  presetHandles,
  sample,
  subtitledSpans,
  subtitlesTrack,
  tidyTracks,
  touchesPeople,
  trackLabel,
  trackLevel,
  trackOf,
} from "../src/project.ts";
import { deepFreeze } from "../src/store.ts";

const SETTINGS = { width: 1920, height: 1080, fps: 30 };

function solid(id: string, track: string, start: number, duration: number): Clip {
  return { id, track, start, duration, color: "blue", fade_in: 0, fade_out: 0, type: "solid", fill: [0, 0, 0, 1], opacity: 1 };
}

test("fresh_ids_skip_existing_clips_and_links_and_wrap_safely", () => {
  const p = newProject("p", "t", SETTINGS);
  p.clips.push({ ...solid("c1", "v1", 0, 10), link: "l2" });
  p.next_id = 1;
  expect(freshId(p, "c")).toBe("c2");
  p.next_id = 2;
  expect(freshId(p, "l")).toBe("l3");
  p.next_id = 9_007_199_254_740_991;
  expect(freshId(p, "c")).toBe("c9007199254740991");
  expect(freshId(p, "c")).toBe("c2");
});

test("mutes_ramp_and_must_run_forwards", () => {
  const mutes = [{ from: 2.0, to: 2.5 }];
  expect(muteGain(mutes, 2.2)).toBe(0);
  expect(muteGain(mutes, 1.9)).toBe(1);
  expect(Math.abs(muteGain(mutes, 2.506) - 0.5)).toBeLessThan(1e-9);
});

test("sound_effects", () => {
  const sound = (path: string, duration: number) =>
    ({ id: "s", name: "s", path, kind: "audio", duration, width: 0, height: 0, fps: 0, has_audio: true }) as Media;
  expect(isSoundEffect(sound("/Users/me/.edit/sfx/shutter-1a2b.wav", 0.17))).toBe(true);
  expect(isSoundEffect(sound("/Users/me/.edit/sfx/riser-9f.wav", 8.0))).toBe(true);
  expect(isSoundEffect(sound("/x/whoosh.wav", 1.2))).toBe(true);
  expect(isSoundEffect(sound("/Users/me/.edit/library/music/0a1b2c3d4e5f/Drone.wav", 240.0))).toBe(true);
  expect(isSoundEffect(sound("/x/library/voiceover.wav", 42.0))).toBe(false);
  expect(isSoundEffect(sound("/x/voiceover.wav", 42.0))).toBe(false);
});

function key(frame: number, value: number, kind: Ease): Keyframe {
  return { frame, value, ease: kind };
}

test("sample_eases_and_holds", () => {
  const keys = [key(0, 0, "hold"), key(10, 10, "linear"), key(20, 0, "linear")];
  expect(sample(keys, -5)).toBe(0);
  expect(sample(keys, 9)).toBe(0);
  expect(Math.abs(sample(keys, 15)! - 5)).toBeLessThan(1e-3);
  expect(sample(keys, 50)).toBe(0);
  expect(sample([], 3)).toBeNull();
});

test("presets_follow_their_curves", () => {
  const close = (a: number, b: number) => Math.abs(a - b) < 0.01;
  const linear = [key(0, 0, "linear"), key(30, 90, "linear")];
  expect(close(sample(linear, 10)!, 30)).toBe(true);
  const inOut = [key(0, 0, "in_out"), key(30, 100, "linear")];
  expect(close(sample(inOut, 15)!, 50)).toBe(true);
  expect(sample(inOut, 3)!).toBeLessThan(3);
  const easeIn = [key(0, 0, "in"), key(10, 1, "linear")];
  expect(close(sample(easeIn, 5)!, ease("in", 0.5))).toBe(true);
});

test("handles_shape_the_segment", () => {
  // A fast start: leave at 10 units/frame, arrive flat.
  const keys: Keyframe[] = [key(0, 0, "linear"), key(20, 100, "linear")];
  keys[0]!.handle_out = { speed: 10, influence: 0.3 };
  keys[1]!.handle_in = { speed: 0, influence: 0.5 };
  expect(sample(keys, 4)!).toBeGreaterThan(30);
  let last = -Infinity;
  for (let frame = 0; frame <= 20; frame++) {
    const value = sample(keys, frame)!;
    expect(value).toBeGreaterThanOrEqual(last - 1e-3);
    last = value;
  }
  expect(Math.abs(sample(keys, 20)! - 100)).toBeLessThan(1e-3);
  // Explicit handles equal to the preset's give the preset's curve.
  const preset = [key(0, 0, "in_out"), key(20, 100, "linear")];
  const [out, inn] = presetHandles("in_out", 5);
  const explicit: Keyframe[] = [
    { ...preset[0]!, handle_out: out },
    { ...preset[1]!, handle_in: inn },
  ];
  for (const frame of [2, 7, 13, 18]) {
    expect(Math.abs(sample(preset, frame)! - sample(explicit, frame)!)).toBeLessThan(1e-4);
  }
});

test("values come out as edit-core's f32s", () => {
  const keys = [key(0, 0.1, "linear"), key(10, 0.7, "linear")];
  const value = sample(keys, 3)!;
  expect(Math.fround(value)).toBe(value);
});

test("tidy_tracks_drops_layers_into_gaps_and_keeps_their_order", () => {
  const project = newProject("p", "t", SETTINGS);
  project.tracks = [];
  const [v1, v2, v3, v4] = [0, 1, 2, 3].map(() => addTrack(project, "video")) as [string, string, string, string];
  addTrack(project, "audio");
  project.clips = [
    solid("footage", v1, 0, 100),
    // A caption alone on V3 with V2 empty under it: drops to V2.
    solid("caption", v3, 0, 20),
    // A flash on V4 over a title on V2: drops to V3 (still above the title), not onto it.
    solid("title", v2, 40, 30),
    solid("flash", v4, 50, 5),
  ];
  const [moved, removed] = tidyTracks(project);
  const trackOf = (id: string) => clipOf(project, id)!.track;
  expect(trackOf("footage")).toBe(v1);
  expect(trackOf("caption")).toBe(v2);
  expect(trackOf("title")).toBe(v2);
  expect(trackOf("flash")).toBe(v3);
  expect([moved, removed]).toEqual([2, 1]);
  expect(project.tracks.some((track) => track.id === v4)).toBe(false);
});

// Dec 4: JavaScriptCore's Object.isFrozen walks a frozen array's every element, and clipOf asked it on each call, so a
// lookup per clip of a big edit held the server's thread for minutes.
test("clip_lookups_in_a_saved_revision_ask_isfrozen_once_per_list", () => {
  const project = newProject("p", "big", SETTINGS);
  const track = project.tracks[0]!.id;
  project.clips = Array.from({ length: 2000 }, (_, i) => solid(`c${i}`, track, i * 5, 5));
  deepFreeze(project);
  const real = Object.isFrozen;
  let asked = 0;
  Object.isFrozen = (value: unknown) => (asked++, real(value));
  try {
    for (let i = 0; i < 2000; i++) expect(clipOf(project, `c${i}`)?.start).toBe(i * 5);
    expect(clipOf(project, "missing")).toBeUndefined();
  } finally {
    Object.isFrozen = real;
  }
  // Once for the list and once per clip, as it's indexed: never again per lookup.
  expect(asked).toBeLessThanOrEqual(2001);
  // A working copy (not frozen) is read as it is now.
  const copy = structuredClone(project) as Project;
  copy.clips[0]!.start = 999;
  expect(clipOf(copy, "c0")?.start).toBe(999);
});

// Dec 5 (#78): a working copy's lookups by id were a walk of the list each, and the audits' track levels a walk of the
// tracks for every clip. They're kept now, and every answer is still the list's as it is.
test("lookups_by_id_follow_a_working_copy_as_it_changes", () => {
  const p = newProject("p", "t", SETTINGS);
  p.tracks = [];
  const [v1, v2, v3] = [0, 1, 2].map(() => addTrack(p, "video")) as [string, string, string];
  p.clips = [solid("a", v1, 0, 5), solid("b", v2, 0, 5), solid("c", v3, 0, 5)];
  expect([clipOf(p, "a")?.id, clipOf(p, "c")?.id, clipOf(p, "x")]).toEqual(["a", "c", undefined]);
  expect([trackLevel(p, v1), trackLevel(p, v3), trackLevel(p, "nope")]).toEqual([0, 2, -1]);
  // Moved, removed, added, renamed: each read as the list is now.
  p.clips.unshift(solid("x", v1, 9, 1));
  expect(clipOf(p, "a")).toBe(p.clips[1]);
  expect(clipOf(p, "x")).toBe(p.clips[0]);
  p.clips.splice(1, 1);
  expect(clipOf(p, "a")).toBeUndefined();
  p.clips[0]!.id = "y";
  expect([clipOf(p, "x"), clipOf(p, "y")?.start]).toEqual([undefined, 9]);
  p.tracks.reverse();
  expect([trackLevel(p, v1), trackLevel(p, v3)]).toEqual([2, 0]);
  expect(trackOf(p, v2)?.id).toBe(v2);
  p.tracks = p.tracks.filter((track) => track.id !== v2);
  expect([trackLevel(p, v2), trackLevel(p, v1), trackOf(p, v2)]).toEqual([-1, 1, undefined]);
  // A saved revision's (frozen) lists: a miss is a miss at once.
  const saved = deepFreeze(structuredClone(p) as Project);
  expect([clipOf(saved, "y")?.start, clipOf(saved, "a"), trackLevel(saved, v3)]).toEqual([9, undefined, 0]);
});

/** tidyTracks as it was before Dec 5: every clip of the project walked for each clip tried, and each looked up by id from the start. */
function tidyTracksBefore(project: Project): [number, number] {
  let moved = 0;
  for (;;) {
    let changed = false;
    for (const kind of ["video", "audio"] as const) {
      const tracks = project.tracks.filter((track) => track.kind === kind && track.subtitles !== true).map((track) => [track.id, track.locked, `${track.hidden === true}/${track.muted === true}`] as const);
      for (let index = 1; index + 1 < tracks.length; index++) {
        const [below, belowLocked, belowState] = tracks[index]!;
        const [here, hereLocked, hereState] = tracks[index + 1]!;
        if (belowLocked || hereLocked || belowState !== hereState) continue;
        for (const id of project.clips.filter((one) => one.track === here).map((one) => one.id)) {
          const clip = project.clips.find((one) => one.id === id)!;
          const [start, end] = [clip.start, clipEnd(clip)];
          if (!project.clips.some((other) => other.track === below && other.start < end && start < clipEnd(other))) {
            clip.track = below;
            moved += 1;
            changed = true;
          }
        }
      }
    }
    if (!changed) break;
  }
  const before = project.tracks.length;
  const firsts = (["video", "audio"] as const).map((kind) => project.tracks.find((track) => track.kind === kind)?.id).filter((id): id is string => id !== undefined);
  const used = new Set(project.clips.map((clip) => clip.track));
  project.tracks = project.tracks.filter((track) => firsts.includes(track.id) || used.has(track.id) || track.subtitles === true);
  return [moved, before - project.tracks.length];
}

/** A messy edit: `clips` layers over `tracks` video tracks (some hidden, one locked), placed at random. */
function layered(seed: number, clips: number, tracks: number): Project {
  let state = seed;
  const random = () => ((state = (state * 1103515245 + 12345) % 2 ** 31) / 2 ** 31);
  const p = newProject("p", "t", SETTINGS);
  p.tracks = [];
  const ids = Array.from({ length: tracks }, () => addTrack(p, "video"));
  addTrack(p, "audio");
  for (const track of p.tracks) {
    if (random() < 0.1) track.hidden = true;
    if (random() < 0.05) track.locked = true;
  }
  p.clips = Array.from({ length: clips }, (_, i) => solid(`c${i}`, ids[Math.floor(random() * tracks)]!, Math.floor(random() * clips * 3), 1 + Math.floor(random() * 60)));
  return p;
}

test("tidy_tracks_moves_the_same_clips_as_before_on_messy_edits", () => {
  for (let seed = 1; seed <= 40; seed++) {
    const ours = layered(seed, 30 + seed * 5, 3 + (seed % 9));
    const theirs = structuredClone(ours) as Project;
    expect(tidyTracks(ours)).toEqual(tidyTracksBefore(theirs));
    expect(ours).toEqual(theirs);
  }
});

// #78: "some ← tidyTracks ← applyWith" held the server's thread 18.6 s for one plan on a 1,700-blur edit.
test("tidy_tracks_on_thousands_of_layers_takes_a_moment", () => {
  const p = layered(7, 6000, 1000);
  const started = performance.now();
  tidyTracks(p);
  // Measured on mandalorian (Dec 5): 2.0 s before (`tidyTracksBefore`), 10 ms now.
  expect(performance.now() - started).toBeLessThan(500);
});

test("speaker_captions_never_take_a_label", () => {
  const label = { style: { label: { text: "Officer:", color: [1, 1, 1, 1], size: 26 } } };
  const caption = mergeClip({ name: "Caption · Sinclair (Officer)", style: { size: 40 } }, label);
  expect((caption.style as Record<string, unknown>).label).toBeUndefined();
  expect((caption.style as Record<string, unknown>).size).toBe(40);
  const subtitle = mergeClip({ name: "Subtitle · Sinclair (Officer)", style: {} }, label);
  expect(((subtitle.style as Record<string, unknown>).label as { text: string }).text).toBe("Officer:");
});

test("merge_patch_follows_rfc_7386", () => {
  const value = { a: 1, style: { size: 10, glow: { enabled: false } } };
  const merged = merge(value, { a: null, style: { glow: { enabled: true } }, b: [1] });
  expect(merged).toEqual({ style: { size: 10, glow: { enabled: true } }, b: [1] });
  expect(merge({ a: 1 }, "replaced")).toBe("replaced");
  expect(merge({ a: 1 }, null)).toEqual({ a: 1 });
});

test("a patch touches people when it can change a label, colour or name", () => {
  expect(touchesPeople({ name: null })).toBe(true);
  expect(touchesPeople({ style: { color: [1, 0, 0, 1] } })).toBe(true);
  expect(touchesPeople({ style: { size: 40 } })).toBe(false);
  expect(touchesPeople({ start: 3 })).toBe(false);
});

test("tracks, labels, in and out, subtitled spans and cuts", () => {
  const project: Project = newProject("p", "t", SETTINGS);
  const subtitles = subtitlesTrack(project);
  expect(project.tracks.map((track) => track.id)).toEqual(["v1", "v2", "v3", subtitles, "a4", "a5"]);
  expect(subtitlesTrack(project)).toBe(subtitles);
  // New video tracks go under the subtitles.
  const v7 = addTrack(project, "video");
  expect(project.tracks.findIndex((track) => track.id === v7)).toBe(3);
  expect(trackLabel(project, "a5")).toBe("A2");
  expect(trackLabel(project, subtitles)).toBe("V5");
  expect(trackLabel(project, "zz")).toBeNull();
  project.clips = [solid("a", "v1", 0, 100)];
  expect(inOut(project)).toBeNull();
  project.mark_in = 10;
  expect(inOut(project)).toEqual([10, 100]);
  project.mark_out = 19;
  expect(inOut(project)).toEqual([10, 20]);
  expect(subtitledSpans(project, 0, 50)).toEqual([[0, 50]]);
  project.segments = [
    { start: 0, end: 20, kind: "other" },
    { start: 20, end: 80, kind: "footage" },
  ];
  expect(subtitledSpans(project, 10, 50)).toEqual([[20, 50]]);
  const dip: Clip = { ...solid("dip", "v2", 40, 20), type: "adjustment", grade: { exposure: 0, contrast: 0, saturation: 0, temperature: 0, vignette: 0 } } as Clip;
  expect(marksCut(dip, 60)).toBe(true);
  expect(marksCut(dip, 50)).toBe(true);
  expect(marksCut(dip, 45)).toBe(false);
  expect(marksCut({ ...solid("t", "v2", 40, 20), type: "text" } as unknown as Clip, 60)).toBe(false);
});

test("insert_time lengthens a cut that clips a word and moves the rest on", () => {
  const p = newProject("p", "t", SETTINGS);
  p.media.push({ id: "m", name: "bodycam", path: "/tmp/b.mp4", kind: "video", duration: 600, width: 1920, height: 1080, fps: 30, has_audio: true, markers: [] } as Media);
  p.media.push({ id: "song", name: "bed", path: "/tmp/s.mp3", kind: "audio", duration: 300, width: 0, height: 0, fps: 0, has_audio: true, markers: [] } as Media);
  p.media.push({ id: "whoosh", name: "whoosh", path: "/tmp/w.wav", kind: "audio", duration: 1, width: 0, height: 0, fps: 0, has_audio: true, markers: [] } as Media);
  const [v1, , , a1, a2] = p.tracks.map((track) => track.id) as [string, string, string, string, string];
  const subs = subtitlesTrack(p);
  const media = (id: string, type: "video" | "audio", track: string, start: number, duration: number, source: string, source_in: number, link?: string): Clip =>
    ({ id, track, start, duration, color: "blue", fade_in: 0, fade_out: 0, type, media: source, source_in, speed: 1, ...(link ? { link } : {}), ...(type === "audio" ? { volume_db: 0 } : { opacity: 1 }) }) as unknown as Clip;
  p.clips.push(
    media("pa", "video", v1, 0, 100, "m", 10, "la"),
    media("sa", "audio", a1, 0, 100, "m", 10, "la"),
    media("pb", "video", v1, 100, 50, "m", 200, "lb"),
    media("sb", "audio", a1, 100, 50, "m", 200, "lb"),
    { ...media("bed", "audio", a2, 0, 200, "song", 0), keyframes: { volume_db: [{ frame: 50, value: -20, ease: "linear" }, { frame: 120, value: -30, ease: "linear" }] } } as Clip,
    { id: "sub", track: subs, start: 80, duration: 20, color: "blue", fade_in: 0, fade_out: 0, type: "text", text: "Unintentionally, sir." } as unknown as Clip,
    { id: "next", track: subs, start: 100, duration: 20, color: "blue", fade_in: 0, fade_out: 0, type: "text", text: "Okay." } as unknown as Clip,
    solid("flash", "v3", 97, 6),
  );
  p.markers = [{ frame: 120, name: "hit" }];
  p.ranges = [{ start: 10, end: 60, name: "before" }, { start: 90, end: 110, name: "across" }, { start: 120, end: 140, name: "after" }];
  // "sir." runs 6 frames past the cut at 100.
  expect(insertTime(p, 100, 6, new Set(["pa", "sa"]), new Set())).toEqual({ moved: 4, lengthened: 4 });
  const at = (id: string) => [clipOf(p, id)!.start, clipOf(p, id)!.duration];
  expect([at("pa"), at("sa"), at("pb"), at("sb")]).toEqual([[0, 106], [0, 106], [106, 50], [106, 50]]);
  // The bed plays on, its ducking after the cut moving with the speech; the subtitle holds to the word; the flash goes with the cut.
  expect(at("bed")).toEqual([0, 206]);
  expect(clipOf(p, "bed")!.keyframes!.volume_db!.map((key) => key.frame)).toEqual([50, 126]);
  expect([at("sub"), at("next"), at("flash")]).toEqual([[80, 26], [106, 20], [103, 6]]);
  expect(p.markers[0]!.frame).toBe(126);
  // Marked stretches stay on what they mark: one across the cut takes the new frames in.
  expect(p.ranges!.map((one) => [one.start, one.end])).toEqual([[10, 60], [90, 116], [126, 146]]);
  // An in point that cut into a word starts sooner in its source; the cut stays.
  insertTime(p, 106, 3, new Set(), new Set(["pb", "sb"]));
  expect([at("pb"), at("sb"), at("next")]).toEqual([[106, 53], [106, 53], [106, 23]]);
  expect((clipOf(p, "sb") as Extract<Clip, { type: "audio" }>).source_in).toBeCloseTo(199.9, 6);
});

test("insert_time carries a coded flash, a caption and a whoosh on the cut with it (#29)", () => {
  const p = newProject("p", "t", SETTINGS);
  p.media.push({ id: "m", name: "interview", path: "/tmp/i.mp4", kind: "video", duration: 600, width: 1920, height: 1080, fps: 30, has_audio: true, markers: [] } as Media);
  p.media.push({ id: "fx", name: "v1-flash", path: "/tmp/flash.mov", kind: "video", duration: 0.2, width: 1920, height: 1080, fps: 30, has_audio: false, markers: [], effect: "v1-flash" } as Media);
  p.media.push({ id: "shutter", name: "shutter", path: "/tmp/s.wav", kind: "audio", duration: 0.5, width: 0, height: 0, fps: 0, has_audio: true, markers: [] } as Media);
  const [v1, v2, v3, a1, a2] = p.tracks.map((track) => track.id) as [string, string, string, string, string];
  const media = (id: string, type: "video" | "audio", track: string, start: number, duration: number, source: string, source_in: number, link?: string): Clip =>
    ({ id, track, start, duration, color: "blue", fade_in: 0, fade_out: 0, type, media: source, source_in, speed: 1, ...(link ? { link } : {}), ...(type === "audio" ? { volume_db: 0 } : { opacity: 1 }) }) as unknown as Clip;
  const caption = (id: string, start: number, duration: number): Clip =>
    ({ id, track: v2, start, duration, color: "blue", fade_in: 0, fade_out: 0, type: "text", name: `Caption · ${id}`, text: "You're not investigating me." }) as unknown as Clip;
  p.clips.push(
    media("pa", "video", v1, 0, 99, "m", 10, "la"),
    media("sa", "audio", a1, 0, 99, "m", 10, "la"),
    media("pb", "video", v1, 99, 60, "m", 200, "lb"),
    media("sb", "audio", a1, 99, 60, "m", 200, "lb"),
    media("flash", "video", v3, 96, 6, "fx", 0),
    media("click", "audio", a2, 96, 5, "shutter", 0),
    media("whoosh", "audio", addTrack(p, "audio"), 93, 6, "shutter", 0),
    caption("cap", 68, 31),
  );
  insertTime(p, 99, 9, new Set(["pa", "sa"]), new Set());
  const at = (id: string) => [clipOf(p, id)!.start, clipEnd(clipOf(p, id)!)];
  expect(at("click")).toEqual([105, 110]);
  expect(at("flash")).toEqual([105, 111]);
  expect(at("cap")).toEqual([68, 108]);
  expect(at("whoosh")).toEqual([102, 108]);
  // The whoosh leading into the cut still ends on it.
  // An in point that stays: the flash starting on it stays too, a caption starting on it starts there.
  p.clips.push(media("flash2", "video", v3, 108, 6, "fx", 0), caption("cap2", 108, 20));
  insertTime(p, 108, 3, new Set(), new Set(["pb", "sb"]));
  expect([at("pb"), at("flash2"), at("cap2")]).toEqual([[108, 171], [108, 114], [108, 131]]);
});
