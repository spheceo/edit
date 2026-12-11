import { beforeAll, describe, expect, test } from "bun:test";

import type { Script } from "@edit/types/writer";

import type { Project } from "../src/model.ts";
import { findAddon, useNative, wrap, type Native } from "../src/native/index.ts";
import { clipEnd, cutTime } from "../src/project.ts";
import { layOut } from "../src/script.ts";
import { applyToEdit, applyToScript, changesOf, editSide, linkOf, removedBy, syncComments } from "../src/script_sync.ts";
import { toParsed, type WriterScript } from "../src/writer_handoff.ts";
import { applyBringBack } from "../src/music_removal.ts";
import { cleanedMarker } from "../src/music_removed.ts";
import { media, project as newProject } from "./helpers/model.ts";

// The ripples are the addon's (edit_core::remove_time): these run against the real one when it's built.
const real = findAddon();
beforeAll(() => {
  if (real !== null) useNative(wrap(require(real) as Native));
});

/** A script of one YouTube video: a range, a cut-in, another range. */
function script(): Script {
  return {
    id: "s1", title: "Case", sourceKind: "youtube", sourceUrl: "https://www.youtube.com/watch?v=dQw4w9WgXcQ", originalPath: "", status: "ready", stage: "", progress: 100, error: null, durationMs: 60_000, revision: 4, createdAt: 0, updatedAt: 0, overview: [], proxyPath: null, words: [],
    clips: [
      { id: "a", startMs: 0, endMs: 10_000 },
      { id: "n", kind: "cut-in", startMs: 0, endMs: 3_000, narration: "Then the call came in." },
      { id: "b", startMs: 20_000, endMs: 30_000 },
    ],
  } as Script;
}

/** The edit made from it, laid out as the import lays it out, and the two agreed on. */
function made(given = script()): [Project, Script] {
  const project = newProject("edit");
  project.media.push(media({ id: "m1", name: "Case.mp4", path: "/case.mp4", kind: "video", duration: 60, width: 1920, height: 1080, fps: 30, has_audio: true }));
  project.script = { source: "writer:s1", blocks: toParsed(given as unknown as WriterScript).blocks.map((block) => (block.kind === "footage" ? { ...block, media: "m1" } : block)) };
  layOut(project);
  const link = linkOf("p", given);
  link.clips = link.clips.map((kept) => ({ ...kept, edit: editSide(project, kept.id)! }));
  given.edit = link;
  return [project, given];
}

const clipOfBlock = (project: Project, origin: string) => project.clips.find((clip) => clip.id === project.script!.blocks.find((block) => block.origin === origin)!.clip)!;

describe.skipIf(real === null)("a script and its edit, kept in step", () => {
  test("every block knows its script clip, and the edit's side reads each range's ends and cut-in's words", () => {
    const [project] = made();
    expect(project.script!.blocks.map((block) => [block.kind, block.origin])).toEqual([["footage", "a"], ["narration", "n"], ["footage", "b"]]);
    expect(editSide(project, "a")).toEqual({ head: 0, tail: 10, text: null });
    expect(editSide(project, "n")).toEqual({ head: 0, tail: 0, text: "Then the call came in." });
  });

  test("a call recording with its music removed, a word brought back mid-way, still reads as the whole range", () => {
    // A sound-only file (a police call), laid out as one: its range plays as sound under a black card.
    const given = script();
    const project = newProject("edit");
    project.media.push(media({ id: "m1", name: "Call.mp3", path: "/call.mp3", kind: "audio", duration: 60, has_audio: true }));
    project.script = { source: "writer:s1", blocks: toParsed(given as unknown as WriterScript).blocks.map((block) => (block.kind === "footage" ? { ...block, media: "m1" } : block)) };
    layOut(project);
    expect(editSide(project, "a")).toEqual({ head: 0, tail: 10, text: null });
    project.media.push(media({ id: "m9", name: "Call (music removed 1).flac", path: "/call-clean.flac", kind: "audio", duration: 60, has_audio: true, markers: [cleanedMarker({ of: "m1", stretches: [[0, 60]] })] }));
    for (const clip of project.clips) if (clip.type === "audio" && clip.media === "m1") clip.media = "m9";
    // 4–6 s of it plays the original again, in its own piece.
    applyBringBack(project, 120, 180, 6, false);
    expect(project.clips.filter((clip) => clip.type === "audio" && clip.start < 300).length).toBe(3);
    expect(editSide(project, "a")).toEqual({ head: 0, tail: 10, text: null });
  });

  /** A sound-only recording laid out from `given`, its music removed, and 4–6 s of its first range brought back. */
  function cleanedCall(given: Script): [Project, Script] {
    const project = newProject("edit");
    project.media.push(media({ id: "m1", name: "Call.mp3", path: "/call.mp3", kind: "audio", duration: 60, has_audio: true }));
    project.script = { source: "writer:s1", blocks: toParsed(given as unknown as WriterScript).blocks.map((block) => (block.kind === "footage" ? { ...block, media: "m1" } : block)) };
    layOut(project);
    const link = linkOf("p", given);
    link.clips = link.clips.map((kept) => ({ ...kept, edit: editSide(project, kept.id)! }));
    given.edit = link;
    project.media.push(media({ id: "m9", name: "Call (music removed 1).flac", path: "/call-clean.flac", kind: "audio", duration: 60, has_audio: true, markers: [cleanedMarker({ of: "m1", stretches: [[0, 60]] })] }));
    for (const clip of project.clips) if (clip.type === "audio" && clip.media === "m1") clip.media = "m9";
    applyBringBack(project, 120, 180, 6, false);
    return [project, given];
  }

  test("a range of a cleaned recording trimmed at its start past its first piece loses that time, all of it", () => {
    const [project, given] = cleanedCall(script());
    const now = structuredClone(given);
    now.clips[0]!.startMs = 5_000;
    applyToEdit(project, now as unknown as WriterScript, changesOf(given.edit!, now));
    expect(editSide(project, "a")).toEqual({ head: 5, tail: 10, text: null });
    const heard = project.clips.filter((clip) => clip.type === "audio" && clip.start < 150 + 1);
    expect(heard.reduce((sum, clip) => sum + Math.min(clip.duration, 150 - clip.start), 0)).toBe(150);
  });

  test("a head trim through pieces at different speeds takes just the source asked for", () => {
    const [project, given] = cleanedCall(script());
    // The last piece (6–10 s) plays at double speed: the range is 0–10 s of the call over 240 frames.
    const last = project.clips.filter((clip) => clip.type === "audio" && clip.start < 300).sort((a, b) => a.start - b.start).at(-1)!;
    if (last.type !== "audio") throw new Error("no sound");
    last.speed = 2;
    last.duration = 60;
    const now = structuredClone(given);
    now.clips[0]!.startMs = 7_000;
    applyToEdit(project, now as unknown as WriterScript, changesOf(given.edit!, now));
    // 6 s in the first two pieces, then 1 s of the fast one: 15 frames, not 30.
    expect(editSide(project, "a")).toEqual({ head: 7, tail: 10, text: null });
  });

  test("a tail trim through pieces at different speeds takes just the source asked for", () => {
    const [project, given] = cleanedCall(script());
    // The first piece (0–4 s) plays at double speed: the range is 0–10 s of the call over 240 frames.
    const first = project.clips.filter((clip) => clip.type === "audio" && clip.start < 300).sort((a, b) => a.start - b.start)[0]!;
    if (first.type !== "audio") throw new Error("no sound");
    const shift = 60;
    first.speed = 2;
    first.duration = 60;
    for (const clip of project.clips) if (clip !== first && clip.start >= 120) clip.start -= shift;
    for (const clip of project.clips) if (clip.type !== "audio" && clip.start === 0 && clipEnd(clip) === 300) clip.duration -= shift;
    const now = structuredClone(given);
    now.clips[0]!.endMs = 3_000;
    applyToEdit(project, now as unknown as WriterScript, changesOf(given.edit!, now));
    // 6 s back through the two plain pieces, then 1 s of the fast one: 15 frames, not 30.
    expect(editSide(project, "a")).toEqual({ head: 0, tail: 3, text: null });
  });

  test("a trim across a stretch cut out of a range keeps just what's asked, the cut-out time playing nothing", () => {
    // Pieces at 0–4 s (1x) and 6–10 s (2x): 4–6 s of the call was cut out of the edit.
    const [project, given] = cleanedCall(script());
    const sounds = project.clips.filter((clip) => clip.type === "audio" && clip.start < 300).sort((a, b) => a.start - b.start);
    const [a, middle, b] = sounds as [Extract<typeof sounds[number], { type: "audio" }>, Extract<typeof sounds[number], { type: "audio" }>, Extract<typeof sounds[number], { type: "audio" }>];
    project.clips = project.clips.filter((clip) => clip !== middle);
    b.start = 120;
    b.speed = 2;
    b.duration = 60;
    for (const clip of project.clips) if (clip.type !== "audio" && clip.start === 0 && clipEnd(clip) === 300) clip.duration = 180;
    for (const clip of project.clips) if (clip.start >= 300) clip.start -= 120;
    expect(editSide(project, "a")).toEqual({ head: 0, tail: 10, text: null });
    const now = structuredClone(given);
    now.clips[0]!.endMs = 2_000;
    applyToEdit(project, now as unknown as WriterScript, changesOf(given.edit!, now));
    // 0–2 s of the first piece stays: 60 frames of its sound, the rest of the run gone.
    expect(editSide(project, "a")).toEqual({ head: 0, tail: 2, text: null });
    const kept = project.clips.filter((clip) => clip.type === "audio" && clip.start < 60);
    expect(kept.map((clip) => [clip.start, clip.duration, clip.type === "audio" && clip.source_in])).toEqual([[0, 60, a.source_in]]);
  });

  test("two ranges of one recording back to back stay two, though one file plays through both", () => {
    const given = script();
    given.clips = [
      { id: "a", startMs: 0, endMs: 10_000 },
      { id: "b", startMs: 10_000, endMs: 20_000 },
    ] as Script["clips"];
    const [project] = cleanedCall(given);
    expect(editSide(project, "a")).toEqual({ head: 0, tail: 10, text: null });
    expect(editSide(project, "b")).toEqual({ head: 10, tail: 20, text: null });
  });

  test("a range trimmed in the script loses that time on every track; one lengthened gains it", () => {
    const [project, given] = made();
    const now = structuredClone(given);
    now.clips[0]!.endMs = 8_000;
    now.clips[2]!.startMs = 18_000;
    applyToEdit(project, now as unknown as WriterScript, changesOf(given.edit!, now));
    const [a, b] = [clipOfBlock(project, "a"), clipOfBlock(project, "b")];
    expect(a.duration).toBe(240);
    // b starts 2 s earlier in its footage and is 2 s longer, right after the cut-in that moved back with a.
    expect(b.type === "video" && b.source_in).toBe(18);
    expect(b.duration).toBe(360);
    expect(editSide(project, "a")!.tail).toBe(8);
    expect(project.script!.blocks[0]!.kind === "footage" && project.script!.blocks[0]!.label).toBe("00:00 - 00:08");
  });

  test("a clip taken out of the script takes its time with it; a cut-in added goes in at the cut after the clip before it", () => {
    const [project, given] = made();
    const length = Math.max(...project.clips.map(clipEnd));
    const now = structuredClone(given);
    now.clips = [now.clips[0]!, { id: "m", kind: "cut-in", startMs: 0, endMs: 3_000, narration: "He was never seen again." }, now.clips[2]!];
    const done = applyToEdit(project, now as unknown as WriterScript, changesOf(given.edit!, now));
    expect(done.voice).toBe(true);
    expect(project.script!.blocks.map((block) => block.origin)).toEqual(["a", "m", "b"]);
    // The old cut-in's time went, the new one's came in at the same cut.
    expect(Math.max(...project.clips.map(clipEnd))).toBe(length);
    expect(project.script!.blocks[1]!.kind === "narration" && project.script!.blocks[1]!.text).toBe("He was never seen again.");
  });

  test("a cut-in reworded before it's voiced changes its card's words", () => {
    const [project, given] = made();
    const now = structuredClone(given);
    now.clips[1]!.narration = "Then the second call came in.";
    const done = applyToEdit(project, now as unknown as WriterScript, changesOf(given.edit!, now));
    expect(done.revoice).toEqual([]);
    expect(project.clips.some((clip) => clip.type === "text" && clip.text === "Then the second call came in.")).toBe(true);
  });

  test("a range trimmed in the edit trims the script; pauses cut inside it don't", () => {
    const [project, given] = made();
    const a = clipOfBlock(project, "a");
    // A pause taken out of the middle of a (frames 90–120): the run's ends stay.
    cutTime(project, 90, 120);
    expect(applyToScript(project, given, given.edit!)).toBe(false);
    // Its last second taken off: the script's range ends a second sooner.
    const end = clipEnd(project.clips.filter((clip) => clip.type === "video" && clip.start < 300).sort((x, y) => clipEnd(y) - clipEnd(x))[0]!);
    cutTime(project, end - 30, end);
    expect(applyToScript(project, given, given.edit!)).toBe(true);
    expect(given.clips[0]!.endMs).toBe(9_000);
    expect(a.id).toBeDefined();
  });

  test("a cut-in reworded or a clip deleted in the edit changes the script", () => {
    const [project, given] = made();
    const block = project.script!.blocks.find((one) => one.origin === "n")!;
    if (block.kind === "narration") block.text = "Then the 911 call came in.";
    project.script!.blocks = project.script!.blocks.filter((one) => one.origin !== "b");
    expect(applyToScript(project, given, given.edit!)).toBe(true);
    expect(given.clips.map((clip) => clip.id)).toEqual(["a", "n"]);
    expect(given.clips[1]!.narration).toBe("Then the 911 call came in.");
  });

  test("a range's first piece cut away in the edit moves the script's in point; all of it deleted takes the clip out", () => {
    const [project, given] = made();
    // The pause after a's first second taken out, then that first second deleted: a now plays from 2 s.
    cutTime(project, 30, 60);
    const a = clipOfBlock(project, "a");
    project.clips = project.clips.filter((clip) => clip.id !== a.id && !(a.link && clip.link === a.link && clip.start === a.start));
    expect(applyToScript(project, given, given.edit!)).toBe(true);
    expect([given.clips[0]!.startMs, given.clips[0]!.endMs]).toEqual([2_000, 10_000]);
    // Every clip of b gone from the timeline (its block still in the edit's script): b is taken out of the script.
    const [fresh, script] = made();
    const b = clipOfBlock(fresh, "b");
    fresh.clips = fresh.clips.filter((clip) => clip.id !== b.id && !(b.link && clip.link === b.link));
    expect(applyToScript(fresh, script, script.edit!)).toBe(true);
    expect(script.clips.map((clip) => clip.id)).toEqual(["a", "n"]);
  });

  test("a comment left on the script after the edit was made reaches the edit's block, on its words; taken off, it goes", () => {
    const [project, given] = made();
    const now = structuredClone(given);
    now.clips[1]!.notes = [{ id: "k1", text: "edit: the porch footage under this", at: 0, anchor: { start: 9, end: 17, quote: "call came" } }];
    now.clips[2]!.notes = [{ id: "k2", text: "edit: blur the plate", at: 0 }];
    // An older handoff's copy of the same comment in the notes isn't kept twice.
    project.script!.blocks.find((block) => block.origin === "b")!.notes = ["edit: blur the plate"];
    expect(changesOf(given.edit!, now).reworded).toEqual([]);
    expect(syncComments(project, now)).toBe(true);
    expect(project.script!.blocks.find((block) => block.origin === "n")!.comments).toEqual([{ id: "k1", text: "edit: the porch footage under this", on: "call came" }]);
    const b = project.script!.blocks.find((block) => block.origin === "b")!;
    expect([b.comments, b.notes]).toEqual([[{ id: "k2", text: "edit: blur the plate" }], undefined]);
    expect(syncComments(project, now)).toBe(false);
    // A ripple through the engine (edit_core::remove_time) keeps them.
    cutTime(project, 0, 30);
    expect(project.script!.blocks.find((block) => block.origin === "n")!.comments).toHaveLength(1);
    now.clips[1]!.notes = [];
    expect(syncComments(project, now)).toBe(true);
    expect(project.script!.blocks.find((block) => block.origin === "n")!.comments).toBeUndefined();
  });

  test("nothing changed is no change, either way", () => {
    const [project, given] = made();
    const change = changesOf(given.edit!, given);
    expect([change.removed, change.trimmed, change.reworded, change.added]).toEqual([[], [], [], []]);
    expect(applyToScript(project, given, given.edit!)).toBe(false);
  });
});

test("an edit that no longer holds most of its script, or any of its cut-ins, never takes them out of it (#189)", () => {
  const long = { ...script(), clips: Array.from({ length: 10 }, (_, i) => (i % 3 === 1 ? { id: `n${i}`, kind: "cut-in" as const, startMs: 0, endMs: 3_000, narration: `Line ${i}.` } : { id: `c${i}`, startMs: i * 10_000, endMs: i * 10_000 + 5_000 })) } as Script;
  const keep = (ids: (id: string) => boolean) => ({ ...long, clips: long.clips.filter((clip) => ids(clip.id)) }) as Script;
  // A clip or two deleted in the edit: an ordinary change.
  expect(removedBy(long, keep((id) => id !== "c0" && id !== "c2"))).toBeNull();
  // Six of ten gone: refused.
  expect(removedBy(long, keep((id) => ["c0", "n1", "c2", "c3"].includes(id)))).toBe("6 of 10 clips, 2 of 3 cut-ins gone from it");
  // Every cut-in gone, the ranges kept (an edit that wrote its own narration): refused too.
  expect(removedBy(long, keep((id) => id.startsWith("c")))).toBe("3 of 10 clips, 3 of 3 cut-ins gone from it");
});
