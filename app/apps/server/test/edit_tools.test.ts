import { afterAll, afterEach, beforeAll, expect, test } from "bun:test";

import * as fs from "node:fs";

import { createApp, type App } from "../src/app.ts";
import { agentCalls, Store } from "../src/store.ts";
import { hooks as planHooks } from "../src/edit_plan.ts";
import { addedClip, AUDIT_KEPT_MS, AUDIT_PENDING_MS, auditedGently, auditHooks, cachedTranscripts, closeGaps, clipRow, EDITING_TOOLS, hooks, introLong, introWithoutArrest, lineSeconds, windowsUnderused, desktopsSparse, graphicsShort, placeSound, registerEditingTools, resolveRefs } from "../src/edit_tools.ts";
import { compactReport } from "../src/edit_stage.ts";
import { dispatch } from "../src/mcp/index.ts";
import { unregistered } from "../src/mcp/registry.ts";
import type { Project } from "../src/model.ts";
import type { Transcript } from "../src/transcribe.ts";
import { findAddon, native, useNative, wrap, type Native } from "../src/native/index.ts";
import { clipOf, newProject } from "../src/project.ts";
import { silentSounds } from "../src/silent_sounds.ts";
import * as jobs from "../src/jobs.ts";
import * as changes from "../src/changes.ts";
import * as progress from "../src/progress.ts";
import { fixtureHome, write, type Fixture } from "./helpers/home.ts";
import { clip, media } from "./helpers/model.ts";

const savedHooks = { ...hooks };
const savedPlanHooks = { ...planHooks };
let savedToken: string | undefined;

beforeAll(() => {
  registerEditingTools();
  // Cloud off: the house sounds import as they are.
  savedToken = process.env.EDIT_RELAY_TOKEN;
  delete process.env.EDIT_RELAY_TOKEN;
  // The packages these tools reach that a test doesn't provide answer as an empty edit would.
  Object.assign(hooks, {
    peopleSummary: () => ({}),
    calloutTiming: () => [],
    subtitleCoverage: () => ({ uncovered: [] }),
    smoothingPending: () => [],
    smoothInBackground: () => [],
    waitForSmoothing: async () => true,
    waitForMaps: async () => {},
    watchInBackground: () => {},
    footageLoudness: async () => {
      throw new Error("no speech");
    },
  });
  Object.assign(planHooks, { oneColourPerPerson: () => [], textOnFaces: () => [] });
});

afterAll(() => {
  Object.assign(hooks, savedHooks);
  Object.assign(planHooks, savedPlanHooks);
  if (savedToken !== undefined) process.env.EDIT_RELAY_TOKEN = savedToken;
});

let fixture: Fixture | null = null;
afterEach(() => {
  fixture?.cleanup();
  fixture = null;
});

function setUp(name: string): { app: App; id: string; fixture: Fixture } {
  fixture = fixtureHome(name);
  changes.start(fixture.app);
  const id = fixture.store.create("tools", { width: 1920, height: 1080, fps: 30 }).project.id;
  fixture.store.setActive(id);
  return { app: fixture.app, id, fixture };
}

async function tool(app: App, name: string, args: Record<string, unknown> = {}, scope: string | null = null) {
  const reply = (await dispatch(app, { id: 1, method: "tools/call", params: { name, arguments: args } }, scope)) as {
    result: { content: { type: string; text?: string; data?: string; mimeType?: string }[]; isError: boolean };
  };
  return reply.result;
}

async function said(app: App, name: string, args: Record<string, unknown> = {}): Promise<string> {
  const result = await tool(app, name, args);
  expect(result.isError, result.content[0]?.text).toBe(false);
  return result.content[0]!.text!;
}

async function refused(app: App, name: string, args: Record<string, unknown> = {}): Promise<string> {
  const result = await tool(app, name, args);
  expect(result.isError).toBe(true);
  return result.content[0]!.text!;
}

const projectOf = (app: App, id: string): Project => app.store.get(id)!.project;

/** A change a person makes on the page: saved as the page saves it (`PUT /api/projects/{id}`), not as Edit's own work. */
async function byHand(app: App, id: string, edit: (project: Project) => void): Promise<void> {
  const live = app.store.get(id)!;
  const project = structuredClone(live.project) as Project;
  edit(project);
  await app.store.replace(id, live.rev, project, "ui");
}

test("closing_a_gap_moves_every_track_together", () => {
  const project = newProject("p", "t", { width: 1920, height: 1080, fps: 30 });
  const solid = (id: string, track: string, start: number, duration: number) =>
    clip({ id, track, start, duration, type: "solid", fill: [0, 0, 0, 1] });
  const [v1, v2] = [project.tracks[0]!.id, project.tracks[1]!.id];
  const heading = [solid("card", v1, 0, 90), solid("words", v2, 0, 90)];
  project.clips = [solid("footage", v1, 90, 100), solid("caption", v2, 120, 30)];
  project.mark_out = 150;
  expect(closeGaps(project, heading)).toBe(90);
  expect(clipOf(project, "footage")!.start).toBe(0);
  expect(clipOf(project, "caption")!.start).toBe(30);
  expect(project.mark_out).toBe(60);
  // Something still playing in the span keeps it open.
  const other = newProject("p", "t", { width: 1920, height: 1080, fps: 30 });
  other.clips = [solid("music", v2, 0, 300), solid("footage", v1, 90, 100)];
  expect(closeGaps(other, [solid("card", v1, 0, 90)])).toBe(0);
  expect(clipOf(other, "footage")!.start).toBe(90);
});

test("batch_refs_become_the_clips_earlier_calls_added", () => {
  const added = [
    addedClip({ type: "text", text: "added clip c12" }),
    addedClip({ type: "text", text: "set opacity keyframes on c12" }),
    addedClip({ type: "text", text: "added text clip c13" }),
  ];
  expect(added).toEqual(["c12", null, "c13"]);
  const args = resolveRefs({ clip_id: "$1", follow: ["$3", "$x", "c9"], n: 2 }, added);
  expect(args).toEqual({ clip_id: "c12", follow: ["c13", "$x", "c9"], n: 2 });
  expect(() => resolveRefs("$2", added)).toThrow("$2: call 2 added no clip");
  expect(() => resolveRefs("$4", added)).toThrow("$4: there's no earlier call 4");
});

test("every editing tool is declared and registered", () => {
  for (const name of EDITING_TOOLS) expect(unregistered()).not.toContain(name);
  // Registering again changes nothing.
  registerEditingTools();
});

test("clip rows and transcript line times read as they always have", () => {
  const project = newProject("p", "t", { width: 1920, height: 1080, fps: 30 });
  const row = (fields: Record<string, unknown>) => clipRow(project, clip(fields));
  expect(row({ id: "c1", track: "v1", start: 0, duration: 30, type: "video", media: "m1", source_in: 12.345, speed: 0.5, link: "l1" })).toBe(
    "c1 V1 video [0,30) m1@12.35s x0.50 link l1",
  );
  expect(row({ id: "c2", track: "a4", start: 5, duration: 10, type: "audio", media: "m1", volume_db: -3.45, name: "Voice-over" })).toBe(
    'c2 A1 audio [5,15) "Voice-over" m1@0.00s -3.5dB',
  );
  expect(
    row({
      id: "c3",
      track: "v2",
      start: 0,
      duration: 3,
      type: "text",
      text: 'He said "go"\nnow',
      style: { label: { text: "Officer:" } },
      keyframes: { y: [{ frame: 0, value: 0 }], opacity: [{ frame: 0, value: 1 }] },
    }),
  ).toBe('c3 V2 text [0,3) "He said \\"go\\" / now" label "Officer:" kf opacity,y');
  expect(lineSeconds("[12.30s] (Officer) hello")).toBe(12.3);
  expect(lineSeconds("1:02.5 hi")).toBe(62.5);
  expect(lineSeconds("No transcribed speech")).toBeNull();
});

test("one call recolours every subtitle of one person", async () => {
  const { app, id } = setUp("tools-person");
  const yellow = [1, 0.85, 0.1, 1];
  const blue = [0.2, 0.5, 1, 1];
  const line = (who: string, start: number, color: number[]) =>
    clip({ id: `s${start}`, type: "text", track: projectOf(app, id).tracks[0]!.id, name: `Subtitle · ${who}`, start, duration: 30, text: "line", style: { color } });
  await app.store.update(id, "test", (project) => {
    project.clips.push(line("Stephanie Lazarus", 0, yellow), line("Jim Nuttall", 30, blue), line("Stephanie Lazarus", 60, yellow));
    savedPlanHooks.oneColourPerPerson(project);
  });
  Object.assign(planHooks, { oneColourPerPerson: savedPlanHooks.oneColourPerPerson });
  try {
    const red = [0.9, 0.15, 0.15, 1];
    const answer = await said(app, "update_clips", { person: "stephanie lazarus", patch: { style: { color: red } } });
    expect(answer).toStartWith("updated 2 clip(s)");
    const project = projectOf(app, id);
    const colours = project.clips.map((one) => (one.type === "text" ? one.style.color.map((c) => Math.round(c * 100) / 100) : null));
    expect(colours).toEqual([red, blue, red]);
    expect(project.people!.find((one) => one.name === "Stephanie Lazarus")!.color).toBe("#e62626");
    expect(await refused(app, "update_clips", { person: "Nobody", patch: {} })).toStartWith("no person Nobody in the cast");
  } finally {
    Object.assign(planHooks, { oneColourPerPerson: () => [] });
  }
});

test("a relabel that would join two people is refused unless merge is explicit; a relabelled person still answers by id", async () => {
  const { app, id } = setUp("tools-relabel-merge");
  const teal = [0, 0.9, 0.8, 1];
  const orange = [1, 0.5, 0, 1];
  const line = (clipId: string, who: string, start: number, color: number[]) =>
    clip({ id: clipId, type: "text", track: projectOf(app, id).tracks[0]!.id, start, duration: 30, text: "line", style: { color, label: { text: who, color } } });
  await app.store.update(id, "test", (project) => {
    project.clips.push(line("s0", "John:", 0, teal), line("s1", "Mary:", 30, orange));
    savedPlanHooks.oneColourPerPerson(project);
  });
  Object.assign(planHooks, { oneColourPerPerson: savedPlanHooks.oneColourPerPerson });
  try {
    const collision = await refused(app, "update_clips", { label: "John:", patch: { style: { label: { text: "Mary:" } } } });
    expect(collision).toContain("relabel would merge John: into Mary:");
    expect(collision).toContain("merge: true");
    expect((projectOf(app, id).clips.find((one) => one.id === "s0") as Extract<Project["clips"][number], { type: "text" }>).style!.label!.text).toBe("John:");
    await said(app, "update_clips", { label: "John:", patch: { style: { label: { text: "Mary:" } } }, merge: true });
    expect((projectOf(app, id).clips.find((one) => one.id === "s0") as Extract<Project["clips"][number], { type: "text" }>).style!.label!.text).toBe("Mary:");
    // A non-colliding relabel creates the person it names, and a follow-up by that person's new id finds them.
    await said(app, "update_clips", { label: "Mary:", patch: { style: { label: { text: "Marie:" } } }, merge: true });
    const marie = projectOf(app, id).people!.find((one) => one.label === "Marie:");
    expect(marie).toBeDefined();
    await said(app, "update_clips", { person: marie!.id, role: "victim" });
    expect(projectOf(app, id).people!.find((one) => one.id === marie!.id)!.role).toBe("victim");
  } finally {
    Object.assign(planHooks, { oneColourPerPerson: () => [] });
  }
});

test("tidy_tracks removes only the empty track this turn made and leaves unrelated clips in place unless move_others is explicit", async () => {
  const { app, id } = setUp("tools-tidy-scope");
  const v2 = projectOf(app, id).tracks.filter((track) => track.kind === "video")[1]!.id;
  const v3 = projectOf(app, id).tracks.filter((track) => track.kind === "video")[2]!.id;
  await app.store.update(id, "test", (project) => {
    project.clips.push(clip({ id: "old", type: "solid", track: v3, start: 0, duration: 30, fill: [0, 0, 0, 1] }));
  });
  const added = (await said(app, "add_clip", { clip: { type: "solid", track: "new", start: 0, duration: 30, fill: [1, 1, 1, 1] } })).replace(/^added clip (\S+).*$/u, "$1");
  await said(app, "delete_clips", { clip_ids: [added] });
  const answer = await said(app, "tidy_tracks");
  expect(answer).toContain("moved 0 clip(s) down, removed 1 empty track(s)");
  expect(answer).toContain("move_others: true");
  expect(clipOf(projectOf(app, id), "old")!.track).toBe(v3);
  const all = await said(app, "tidy_tracks", { move_others: true });
  expect(all).toContain("moved 1 clip(s) down");
  expect(clipOf(projectOf(app, id), "old")!.track).toBe(v2);
});

test("a music bed asked for longer than its file is tiled through the source, and a piece placed where one ends continues from it", async () => {
  const { app, id } = setUp("tools-music-loop");
  await app.store.update(id, "test", (project) => {
    project.media.push(media({ id: "song", name: "Song.wav", path: "/music/Song.wav", kind: "audio", duration: 20, has_audio: true, library: "music" }));
  });
  const first = await placeSound(app.store, id, "song", "Song", [], [0], { volume_db: 0, seconds: 55, lead: null, fade_out: 1, color: "green" });
  expect(first).toContain("placed Song at 0.00s");
  let clips = projectOf(app, id).clips.filter((one) => one.type === "audio" && one.media === "song");
  expect(clips.map((one) => [one.start, one.duration, one.type === "audio" ? one.source_in : null])).toEqual([
    [0, 600, 0],
    [600, 600, 0],
    [1200, 450, 0],
  ]);
  expect(clips[0]!.fade_out).toBe(0);
  expect(clips[2]!.fade_out).toBe(30);

  // A fresh bed placed exactly where a 10-second piece ends picks up at source_in 10 rather than restarting.
  await app.store.update(id, "test", (project) => {
    project.clips = [];
  });
  await placeSound(app.store, id, "song", "Song", [], [0], { volume_db: 0, seconds: 10, lead: null, fade_out: 0, color: "green" });
  await placeSound(app.store, id, "song", "Song", [], [10], { volume_db: 0, seconds: null, lead: null, fade_out: 0, color: "green" });
  clips = projectOf(app, id).clips.filter((one) => one.type === "audio" && one.media === "song");
  expect(clips.map((one) => [one.start, one.duration, one.type === "audio" ? one.source_in : null])).toEqual([
    [0, 300, 0],
    [300, 300, 10],
  ]);

  // Placing the same bed again at the passage's start replaces the whole passage, leaving no looped tail beneath it.
  await placeSound(app.store, id, "song", "Song", [], [0], { volume_db: 0, seconds: 55, lead: null, fade_out: 1, color: "green" });
  clips = projectOf(app, id).clips.filter((one) => one.type === "audio" && one.media === "song");
  expect(clips.map((one) => [one.start, one.duration, one.type === "audio" ? one.source_in : null])).toEqual([
    [0, 600, 0],
    [600, 600, 0],
    [1200, 450, 0],
  ]);
});

test("a colour set by hand off a person's role is put back, and the agent is told it's the colour code and how to change it (Woman Swears, Nov 30)", async () => {
  const { app, id } = setUp("tools-person-role-colour");
  const teal = [0, 0.898, 0.78, 1];
  const line = (start: number) =>
    clip({ id: `s${start}`, type: "text", track: projectOf(app, id).tracks[0]!.id, name: "Subtitle · Officer", start, duration: 30, text: "line", style: { color: teal, label: { text: "Officer:", color: teal } } });
  await app.store.update(id, "test", (project) => {
    project.clips.push(line(0), line(30));
    savedPlanHooks.oneColourPerPerson(project);
    project.people = project.people!.map((one) => ({ ...one, role: "officer" }));
    savedPlanHooks.oneColourPerPerson(project);
  });
  Object.assign(planHooks, { oneColourPerPerson: savedPlanHooks.oneColourPerPerson });
  try {
    const purple = [0.48, 0.42, 1, 1];
    const answer = await said(app, "update_clips", { label: "Officer:", patch: { style: { label: { color: purple } } } });
    expect(answer).toContain("each in their role's colour everywhere; two share one only when their lines are never within 2 minutes of each other");
    expect(answer).toContain("isn't the person's role's goes back to it: that's the team's colour code, not a fault. For another colour, give the person another role");
    expect(answer).not.toContain("one colour each, kept apart");
    expect(projectOf(app, id).people!.find((one) => one.label === "Officer:")!.color).toBe("#00e5c7");
    // A change that asks for no colour says nothing of putting one back.
    expect(await said(app, "update_clips", { label: "Officer:", patch: { opacity: 0.9 } })).not.toContain("goes back");
  } finally {
    Object.assign(planHooks, { oneColourPerPerson: () => [] });
  }
});

test("a clip of footage added without its duration runs to its media's end; anything else is told to give one", async () => {
  const { app, id } = setUp("tools-clip-duration");
  // duration left out (the M1 trial, Nov 22: "missing field `duration`"): footage runs to its media's end; a solid is told what to give.
  await app.store.update(id, "test", (project) => {
    project.media.push(media({ id: "m9", name: "tape", path: "/nowhere/tape.mp4", kind: "video", duration: 12, width: 1920, height: 1080, fps: 30 }));
  });
  const whole = (await said(app, "add_clip", { clip: { type: "video", media: "m9", start: 0, source_in: 2 } })).replace("added clip ", "");
  expect(clipOf(projectOf(app, id), whole)!.duration).toBe(300);
  expect(await refused(app, "add_clip", { clip: { type: "solid", start: 0, fill: [0, 0, 0, 1] } })).toBe(
    "duration is required here: the clip's length in frames at the edit's fps (only a clip of footage or sound can leave it out, to run to its media's end)",
  );
});

test("a picture of footage placed with sound: true brings its sound, linked as an import links them; alone it goes alone; its sound asked for after is that one", async () => {
  const { app, id } = setUp("tools-clip-sound");
  // The phone's test (Dec 9): "Put the clip I uploaded on the timeline, whole" took a second call to add the sound and link it.
  await app.store.update(id, "test", (project) => {
    project.media.push(media({ id: "m9", name: "phone-test.mp4", path: "/nowhere/phone-test.mp4", kind: "video", duration: 8, width: 1280, height: 720, fps: 30, has_audio: true }));
    project.media.push(media({ id: "m10", name: "silent.mp4", path: "/nowhere/silent.mp4", kind: "video", duration: 4, width: 1280, height: 720, fps: 30 }));
  });
  const answer = await said(app, "add_clip", { clip: { type: "video", media: "m9", start: 30, source_in: 1, sound: true } });
  const [, picture, sound] = /^added clip (c\d+) with its sound, clip (c\d+) on a\d+, linked to it$/u.exec(answer)!;
  let project = projectOf(app, id);
  const [shown, heard] = [clipOf(project, picture!)!, clipOf(project, sound!)!];
  expect(shown.duration).toBe(210);
  expect(heard).toMatchObject({ type: "audio", media: "m9", start: 30, duration: 210, source_in: 1 });
  // One link id the two share, as import.ts places footage.
  expect(shown.link).toMatch(/^l\d+$/u);
  expect(heard.link).toBe(shown.link);
  // An agent adding that sound itself, linked by the picture's id or its link, is told it's there: still one sound.
  for (const link of [picture, shown.link]) {
    expect(await said(app, "add_clip", { clip: { type: "audio", media: "m9", start: 30, source_in: 1, link } })).toBe(`clip ${sound} is already that picture's sound (it came with it), so nothing was added`);
  }
  // A plan's add does the same.
  const base = (await app.store.get(id))!.rev;
  await said(app, "apply_edit_plan", { base_rev: base, operations: [{ op: "add", clip: { type: "video", media: "m9", start: 600, duration: 60, source_in: 0, sound: true } }] });
  project = projectOf(app, id);
  expect(project.clips.filter((clip) => clip.type === "audio" && clip.start === 600)).toHaveLength(1);
  // Without it, or for footage with no sound, the picture goes alone (B-roll).
  expect(await said(app, "add_clip", { clip: { type: "video", media: "m9", start: 900, duration: 30 } })).toMatch(/^added clip c\d+$/u);
  expect(await said(app, "add_clip", { clip: { type: "video", media: "m10", start: 300, sound: true } })).toMatch(/^added clip c\d+$/u);
  expect(projectOf(app, id).clips.filter((clip) => clip.type === "audio")).toHaveLength(2);
});

test("adding, changing and removing clips answer", async () => {
  const { app, id } = setUp("tools-clips");
  expect(await said(app, "add_clip", { clip: { type: "text", text: "Hello", start: 30, duration: 60, color: "pink" } })).toMatch(/^added clip c\d+$/);
  const text = projectOf(app, id).clips[0]!;
  expect(text).toMatchObject({ type: "text", start: 30, duration: 60, color: "pink", track: projectOf(app, id).tracks[1]!.id });
  expect(await said(app, "add_clip", { clip: { type: "solid", start: 0, duration: 30, fill: [0, 0, 0, 1] } })).toMatch(/^added clip c\d+$/);
  expect(await refused(app, "add_clip", { clip: { type: "video", start: 0, duration: 30 } })).toBe("clip: missing field `media`");
  expect(await refused(app, "add_clip", {})).toBe("clip must be an object");
  const updated = await said(app, "update_clip", { clip_id: text.id, patch: { start: 90 } });
  expect(updated.startsWith(`updated ${text.id}: {"id":"${text.id}"`)).toBe(true);
  expect(clipOf(projectOf(app, id), text.id)!.start).toBe(90);
  expect(await refused(app, "update_clip", { clip_id: "nope", patch: {} })).toBe("no clip nope");
  expect(await refused(app, "update_clip", { clip_id: text.id, patch: { start: "soon" } })).toBe(
    'patched clip is invalid: invalid type: string "soon", expected i64',
  );
  expect(await said(app, "update_clips", { clip_ids: [text.id], patch: { opacity: 0.5 } })).toBe(`updated 1 clip(s): ${text.id}`);
  expect(await said(app, "update_clips", { track: text.track, start: 2, patch: { opacity: 0.5 } })).toBe(`updated 1 clip(s): ${text.id}`);
  expect(await said(app, "update_clips", { label: "Nobody:", patch: { opacity: 0.5 } })).toBe("no clips matched; nothing changed");
  expect(await refused(app, "update_clips", { patch: {} })).toBe("pick the clips: clip_ids, label, person or track");
  expect(await said(app, "set_keyframes", { clip_id: text.id, param: "opacity", keyframes: [{ frame: 10, value: 1 }, { frame: 0, value: 0 }] })).toBe(
    `set opacity keyframes on ${text.id}`,
  );
  expect(clipOf(projectOf(app, id), text.id)!.keyframes!.opacity!.map((key) => key.frame)).toEqual([0, 10]);
  expect(await refused(app, "set_keyframes", { clip_id: text.id, param: "volume_db", keyframes: [] })).toBe(
    "volume_db is not animatable here; use one of opacity, x, y, scale, rotation, shake, size, tracking, glow.radius, glow.strength, leader.x, leader.y",
  );
  expect(await refused(app, "set_keyframes", { clip_id: text.id, param: "opacity" })).toBe(
    "keyframes: invalid type: null, expected a sequence",
  );
  expect(await said(app, "set_in_out", { in: 1, out: 2 })).toBe(`in/out: 1.00s to 2.03s (31 frames), marked to export as "In–out"`);
  expect(await refused(app, "set_in_out", { in: 3 })).toBe("mark_in must not come after mark_out");
  expect(await said(app, "set_in_out", { in: null, out: null })).toBe("in and out points cleared");
  expect(await said(app, "delete_clips", { clip_ids: [text.id] })).toBe("deleted 1 clip(s)");
  expect(await refused(app, "delete_clips", {})).toBe("invalid type: null, expected a sequence");
  // Only the solid is left, on V2: V3 and A2 go (V1 and A1 always stay).
  expect(await said(app, "tidy_tracks")).toBe("moved 0 clip(s) down, removed 0 empty track(s); clips and empty tracks this turn didn't add or change were left where they were (move_others: true packs the whole edit)");
});

// Dec 5, #77: given no track, a parented blur went onto the lowest free track (V2), under the B-roll it was for.
test("add_clip with a parent and no track lands just above the parent's track", async () => {
  const { app, id } = setUp("tools-parented-blur");
  await app.store.update(id, "test", (project) => {
    project.media.push(media({ id: "m9", name: "tape", path: "/nowhere/tape.mp4", kind: "video", duration: 12, width: 1920, height: 1080, fps: 30 }));
    const v3 = project.tracks.filter((track) => track.kind === "video")[2]!.id;
    project.clips.push(clip({ id: "roll", type: "video", track: v3, start: 0, duration: 120, media: "m9" }));
  });
  const added = (await said(app, "add_clip", { clip: { type: "adjustment", start: 10, duration: 30, parent: "roll", blur: { radius: 20, x: 0, y: 0, width: 300, height: 120 } } })).replace(/^added clip (\S+).*$/u, "$1");
  const project = projectOf(app, id);
  const order = project.tracks.map((track) => track.id);
  expect(order.indexOf(clipOf(project, added)!.track)).toBe(order.indexOf(clipOf(project, "roll")!.track) + 1);
});

test("deleting a card can close the gap it leaves and drop it from the script", async () => {
  const { app, id, fixture } = setUp("tools-gap");
  await fixture.store.update(id, "test", (project) => {
    const [v1, v2] = [project.tracks[0]!.id, project.tracks[1]!.id];
    project.clips.push(clip({ id: "card", track: v1, start: 0, duration: 90, type: "solid" }));
    project.clips.push(clip({ id: "after", track: v2, start: 90, duration: 30, type: "solid" }));
    project.script = { blocks: [{ kind: "narration", text: "Words.", clip: "card" }] };
  });
  expect(await said(app, "delete_clips", { clip_ids: ["card"], close_gap: true, drop_from_script: true })).toBe(
    "deleted 1 clip(s); closed 90 frame(s) of gap",
  );
  const project = projectOf(app, id);
  expect(clipOf(project, "after")!.start).toBe(0);
  expect(project.script!.blocks).toEqual([]);
});

test("a project too big to send whole gives its clips up to the budget and says where to carry on", async () => {
  const { app } = setUp("tools-big");
  for (let at = 0; at < 400; at++) {
    await said(app, "add_clip", { clip: { type: "solid", track: "v2", start: 30 + at * 2, duration: 2, fill: [0, 0, 0, 1], name: "x".repeat(60) } });
  }
  const big = await said(app, "get_project");
  expect(big.length).toBeLessThan(37_000);
  const cut = JSON.parse(big) as { clips_shown: { shown: number; of: number; next_start_seconds: number }; project: Project };
  expect(cut.clips_shown.of).toBe(400);
  expect(cut.project.clips.length).toBe(cut.clips_shown.shown);
  const after = JSON.parse(await said(app, "get_project", { start: cut.clips_shown.next_start_seconds })) as { project: Project };
  expect(after.project.clips[0]!.start).toBe(Math.round(cut.clips_shown.next_start_seconds * 30));
});

test("agent reads pick up replaced, removed and repaired transcripts", () => {
  const { app, id, fixture } = setUp("transcript-refresh");
  const path = fixture.dir + "/source.mp4";
  write(path, "");
  const project = structuredClone(projectOf(app, id));
  project.media.push(media({ id: "m", kind: "video", name: "source", path, duration: 1, has_audio: true }));
  const transcript = app.media.paths(path).transcript;
  const words = (text: string) => JSON.stringify({ model: "scribe", words: [{ text, start: 0, end: 1 }] });
  const read = () => cachedTranscripts(app, project, true).get("m")?.words[0]?.text;
  write(transcript, words("one"));
  expect(read()).toBe("one");
  write(transcript + ".next", words("two"));
  fs.renameSync(transcript + ".next", transcript);
  expect(read()).toBe("two");
  fs.unlinkSync(transcript);
  expect(read()).toBeUndefined();
  write(transcript, "{");
  expect(read()).toBeUndefined();
  write(transcript, words("new"));
  expect(read()).toBe("new");
});

test("markers, the project and the edit context read back as JSON", async () => {
  const { app, id } = setUp("tools-read");
  expect(await said(app, "markers")).toBe('{"markers":[]}');
  expect(await said(app, "markers", { add: [{ name: "door slam", frame: 40 }] })).toBe(
    '{"added":[{"frame":40,"name":"door slam"}],"markers":["door slam@40"],"removed":0}',
  );
  expect(await refused(app, "markers", { add: [{ frame: 1 }] })).toBe('add 1: name is required ("door slam")');
  await said(app, "add_clip", { clip: { type: "solid", track: "v1", start: 0, duration: 30, fill: [0, 0, 0, 1] } });
  const project = JSON.parse(await said(app, "get_project")) as Record<string, unknown>;
  expect(project.rev).toBe(3);
  expect(project.duration_frames).toBe(30);
  expect(project.duration_seconds).toBe(1);
  expect(project.track_labels).toEqual({ v1: "V1", v2: "V2", v3: "V3", a4: "A1", a5: "A2" });
  expect((project.project as Project).id).toBe(id);
  const context = JSON.parse(await said(app, "get_edit_context")) as Record<string, unknown>;
  expect(Object.keys(context)).toEqual([
    "audit",
    "clips",
    "cut_ins",
    "duration_frames",
    "footage_blocks",
    "id",
    "markers",
    "media",
    "rev",
    "sections",
    "settings",
    "smoothing",
    "speaker_line_counts",
    "style",
    "subtitles_in_span",
    "times",
    "tracks",
  ]);
  expect(context.clips).toEqual(["c6 V1 solid [0,30)"]);
  expect(context.tracks).toEqual(["v1 V1", "v2 V2", "v3 V3", "a4 A1", "a5 A2"]);
  expect(context.markers).toEqual(["door slam@40"]);
  expect(context.audit).toEqual({ clips: 1, frames: 30, issues: [] });
  const byId = JSON.parse(await said(app, "get_edit_context", { clip_ids: ["c6"] })) as Record<string, unknown>;
  expect(Object.keys(byId)).toEqual(["audit", "clips", "duration_frames", "rev"]);
  expect((byId.clips as { id: string }[])[0]!.id).toBe("c6");
  const transcript = JSON.parse(await said(app, "get_edit_context", { include_transcript: true })) as Record<string, unknown>;
  expect(transcript.transcript).toBe("No transcribed speech on the timeline.");
});

test("the script's comments come with the frame their words are said at (Nov 10: \"follow at that exact moment\")", async () => {
  const { app, id, fixture } = setUp("tools-comments");
  fixture.native.sections = () => ({ intro: null, intro_splits: 1, outro: null, parts: [] });
  const path = `${fixture.dir}/bodycam.mp4`;
  write(path, "");
  const words = ["A", "grandmother", "keeps", "other", "people's", "children."].map((text, at) => ({ text, start: 20 + at * 0.5, end: 20.4 + at * 0.5, speaker: "speaker_0" }));
  write(app.media.paths(path).transcript, JSON.stringify({ model: "scribe_v2", language: "eng", words }));
  await fixture.store.update(id, "test", (project) => {
    project.media.push(media({ id: "m", name: "bodycam.mp4", path, kind: "video", duration: 60, width: 1920, height: 1080, fps: 30, has_audio: true }));
    const [v1, v2] = project.tracks.map((track) => track.id);
    project.clips.push(
      clip({ id: "card", track: v1, start: 0, duration: 100, type: "solid", fill: [0, 0, 0, 1] }),
      clip({ id: "range", track: v1, start: 100, duration: 120, type: "video", media: "m", source_in: 19 }),
      clip({ id: "after", track: v2, start: 220, duration: 30, type: "solid", fill: [0, 0, 0, 1] }),
    );
    project.script = {
      blocks: [
        { kind: "narration", text: "Then the call came in, from a home.", clip: "card", comments: [{ id: "k1", text: "edit: the porch footage here", on: "from a home" }, { id: "k2", text: "edit: dark music" }] },
        { kind: "footage", url: "https://youtu.be/dQw4w9WgXcQ", file: "youtube:dQw4w9WgXcQ", start: 19, end: 23, label: "00:19 - 00:23", clip: "range", comments: [{ id: "k3", text: "edit: zoom in", on: "other people's children" }] },
      ],
    };
  });
  const context = JSON.parse(await said(app, "get_edit_context")) as { script_comments: unknown[] };
  expect(context.script_comments).toEqual([
    { at: 0, cut_in: 1, text: "edit: dark music" },
    // A card not voiced yet: where its words fall through it.
    { at: 66, cut_in: 1, on: "from a home", text: "edit: the porch footage here" },
    // In the footage: the frame "other" is heard (20 + 1.5 s, the clip from 19 s at frame 100).
    { at: 175, footage_block: 1, on: "other people's children", text: "edit: zoom in" },
  ]);
});

test("a long commentary overview keeps timeline clips visible and full production notes available by chapter", async () => {
  const { app, id, fixture } = setUp("commentary-overview");
  fixture.native.sections = () => ({ intro: null, intro_splits: 1, outro: null, parts: [] });
  const narration = "A long narration paragraph with precise production requirements. ".repeat(20);
  const note = "The complete anchored production note. ".repeat(40);
  await fixture.store.update(id, "test", (p) => {
    p.style = "commentary";
    p.media.push(media({ id: "vo", name: "Narrator", path: "/vo.wav", kind: "audio", duration: 4, has_audio: true }), media({ id: "source", name: "Source", path: "/source.mp4", kind: "video", duration: 4 }));
    p.script = { blocks: [] };
    for (let i = 0; i < 82; i++) {
      p.clips.push(clip({ id: `card${i}`, type: "solid", track: "v1", start: i * 100, duration: 100, name: `Cut-in ${i + 1}`, link: `link${i}`, fill: [0,0,0,1] }), clip({ id: `words${i}`, type: "text", track: "v2", start: i * 100, duration: 100, text: narration, link: `link${i}` }), clip({ id: `voice${i}`, type: "audio", track: "a4", start: i * 100, duration: 100, media: "vo" }));
      p.script.blocks.push({ kind: "narration", text: narration, notes: [`Chapter: ${Math.floor(i / 10)}`, note], clip: `card${i}`, voiceover: `voice${i}` });
    }
    p.clips.push(clip({ id: "evidence", type: "video", track: "v1", start: 8200, duration: 100, media: "source" }));
  });
  const answer = await said(app, "get_edit_context");
  const overview = JSON.parse(answer);
  expect(answer.length).toBeLessThan(36_000);
  expect(overview.clips.some((row: string) => row.startsWith("evidence V1 video [8200,8300)"))).toBe(true);
  expect(overview.cut_ins).toHaveLength(82);
  expect(overview.cut_ins[0].text.length).toBe(160);
  expect(overview.audit.issue_counts.commentary_placeholder).toBe(82);
  const chapter = JSON.parse(await said(app, "get_edit_context", { start: 0, end: 3 }));
  expect(chapter.cut_ins[0].text).toBe(narration);
  expect(chapter.cut_ins[0].notes).toContain(note);
});

test("the edit context keeps to its budget, saying how many clips it left out", async () => {
  const { app, id, fixture } = setUp("tools-budget");
  await fixture.store.update(id, "test", (project) => {
    for (let index = 0; index < 1500; index++) {
      project.clips.push(
        clip({ id: `x${index}`, track: "v1", start: index * 10, duration: 10, type: "text", text: `line number ${index} of a long edit` }),
      );
    }
  });
  const answer = await said(app, "get_edit_context");
  const context = JSON.parse(answer) as Record<string, unknown>;
  // Near the budget: the clips fill what the rest leaves (their list's brackets and the note on what was cut come on top, as in the Rust).
  expect(Buffer.byteLength(answer)).toBeLessThanOrEqual(36_200);
  expect(Buffer.byteLength(answer)).toBeGreaterThan(35_900);
  expect(context.clips_cut).toBe(`${(context.clips as string[]).length} of 1500 clips shown; narrow with section, start/end or clip_ids`);
  // Narrowed to a span, it all fits.
  const narrow = JSON.parse(await said(app, "get_edit_context", { start: 0, end: 10 })) as Record<string, unknown>;
  expect((narrow.clips as string[]).length).toBe(30);
  expect(narrow.clips_cut).toBeUndefined();
});

test("a batch keeps the plan's last read for checking a subsequent hand edit", async () => {
  const { app, id } = setUp("tools-batch-plan");
  await app.store.update(id, "test", (project) => {
    project.clips.push(clip({ id: "t1", type: "text", track: project.tracks[0]!.id, start: 0, duration: 30, text: "first" }));
  });
  const { rev } = JSON.parse(await said(app, "get_edit_context"));
  const calls = Array.from({ length: 6 }, (_, i) => ({
    tool: "add_clip", args: { clip: { type: "text", text: "Title", start: 60 + 60 * i, duration: 30 } },
  }));
  expect((await tool(app, "batch", { calls })).isError).toBeFalsy();
  await byHand(app, id, (project) => { project.clips[0]!.duration = 20; });
  const operations = [{ op: "update", select: { ids: ["t1"] }, patch: { duration: 40 } }];
  expect(await refused(app, "apply_edit_plan", { base_rev: rev, operations })).toContain("clips t1 changed");
  const separate = [{ op: "add", clip: { type: "text", text: "End", start: 500, duration: 30 } }];
  expect(JSON.parse(await said(app, "apply_edit_plan", { base_rev: rev, operations: separate })).saved).toBe(true);
  expect(projectOf(app, id).clips[0]!.duration).toBe(20);
  expect(projectOf(app, id).clips).toHaveLength(8);
});

test("a plan on a revision the agent was shown still saves over background media changes, never over a changed clip", async () => {
  const { app, id } = setUp("tools-plan-rebase");
  await app.store.update(id, "test", (project) => {
    project.media.push(media({ id: "m1", name: "a.mp4", path: "/tmp/edit-test-a.mp4", kind: "video", duration: 10 }));
  });
  const shown = JSON.parse(await said(app, "get_edit_context")) as { rev: number };
  // A cloud upload (or a smoothed shot) swaps a file in while the agent plans.
  await app.store.update(id, "cloud", (project) => {
    project.media[0]!.path = "/tmp/edit-test-b.mp4";
  });
  const operations = [{ op: "add", clip: { type: "solid", track: "v1", start: 0, duration: 30, fill: [0, 0, 0, 1] } }];
  const done = JSON.parse(await said(app, "apply_edit_plan", { base_rev: shown.rev, operations })) as Record<string, unknown>;
  expect(done).toMatchObject({ rev: shown.rev + 2, saved: true });
  expect(projectOf(app, id).media[0]!.path).toBe("/tmp/edit-test-b.mp4");
  expect(projectOf(app, id).clips.length).toBe(1);
  // Someone changed that clip by hand meanwhile: a plan changing it too is refused, naming it.
  const again = JSON.parse(await said(app, "get_edit_context")) as { rev: number };
  const clipId = projectOf(app, id).clips[0]!.id;
  await byHand(app, id, (project) => {
    project.clips[0]!.duration = 20;
  });
  const update = [{ op: "update", select: { ids: [clipId] }, patch: { duration: 45 } }];
  expect(await refused(app, "apply_edit_plan", { base_rev: again.rev, operations: update })).toBe(
    `revision conflict: expected ${again.rev}, current ${again.rev + 1}; clips ${clipId} changed since you read it; nothing saved; refresh get_edit_context`,
  );
  expect(projectOf(app, id).clips[0]!.duration).toBe(20);
  // One that leaves it alone goes on top, the hand edit kept (Nov 8 audit, 2d: 13 plans refused on Marc's Mac over hand edits elsewhere).
  const added = JSON.parse(await said(app, "apply_edit_plan", { base_rev: again.rev, operations })) as Record<string, unknown>;
  expect(added).toMatchObject({ rev: again.rev + 2, saved: true });
  expect(projectOf(app, id).clips.length).toBe(2);
  expect(projectOf(app, id).clips[0]!.duration).toBe(20);
});

// Dec 5, #76: between a plan's read and its save (its pictures made, the edit audited: seconds), effect renders landing
// every few seconds saved the project, and the save at the read's revision lost every time ("the background saves keep
// winning the race"); a render landing inside one of the agent's own calls counted as the agent's and pushed the
// revision it planned on out of what it was shown.
test("a plan saves over Edit's own saves landing while it's made, and a background save inside an agent call isn't the agent's", async () => {
  const { app, id } = setUp("tools-plan-race");
  await app.store.update(id, "test", (project) => {
    project.media.push(media({ id: "m1", name: "a.mp4", path: "/tmp/edit-test-a.mp4", kind: "video", duration: 10 }));
  });
  const shown = JSON.parse(await said(app, "get_edit_context")) as { rev: number };
  const store = app.store;
  const replace = store.replace.bind(store);
  let landed = 0;
  // Three renders land just as the plan saves, each one at the moment it would have saved.
  store.replace = async (...args: Parameters<typeof store.replace>) => {
    if (landed < 3) {
      landed += 1;
      await store.update(id, "effects", (project) => void (project.media[0]!.path = `/tmp/edit-test-render-${landed}.mp4`), undefined, { background: true });
    }
    return replace(...args);
  };
  try {
    const operations = [{ op: "add", clip: { type: "solid", track: "v1", start: 0, duration: 30, fill: [0, 0, 0, 1] } }];
    const done = JSON.parse(await said(app, "apply_edit_plan", { base_rev: shown.rev, operations })) as Record<string, unknown>;
    expect(done).toMatchObject({ rev: shown.rev + 4, saved: true });
  } finally {
    store.replace = replace;
  }
  expect(projectOf(app, id).media[0]!.path).toBe("/tmp/edit-test-render-3.mp4");
  expect(projectOf(app, id).clips.length).toBe(1);
  // What the agent was shown takes the renders along: its next plan, on the plan's revision, goes on.
  const after = store.get(id)!.rev;
  const more = [{ op: "add", clip: { type: "solid", track: "v1", start: 60, duration: 30, fill: [1, 1, 1, 1] } }];
  // A render landing inside one of its calls (as a render it waits on would) is Edit's, not the agent's.
  await agentCalls.run({ active: true, tool: "export" }, () => store.update(id, "effects", (project) => void (project.media[0]!.path = "/tmp/edit-test-render-4.mp4"), undefined, { background: true }));
  await agentCalls.run({ active: true, tool: "export" }, () => store.update(id, "effects", (project) => void (project.media[0]!.path = "/tmp/edit-test-render-5.mp4"), undefined, { background: true }));
  await agentCalls.run({ active: true, tool: "export" }, () => store.update(id, "effects", (project) => void (project.media[0]!.path = "/tmp/edit-test-render-6.mp4"), undefined, { background: true }));
  const next = JSON.parse(await said(app, "apply_edit_plan", { base_rev: after, operations: more })) as Record<string, unknown>;
  expect(next).toMatchObject({ rev: after + 4, saved: true });
  expect(projectOf(app, id).clips.length).toBe(2);
});

// Nov 8 audit (2d): every tool but apply_edit_plan wrote with no revision
// check, so the agent silently won over a hand edit made while it worked.
test("an agent tool changing what was edited by hand since the agent read it is refused; one changing something else goes on top", async () => {
  const { app, id } = setUp("tools-hand-edit");
  await app.store.update(id, "test", (project) => {
    project.clips.push(clip({ id: "t1", type: "text", track: project.tracks[0]!.id, start: 0, duration: 30, text: "first" }));
    project.clips.push(clip({ id: "t2", type: "text", track: project.tracks[0]!.id, start: 60, duration: 30, text: "second" }));
  });
  await said(app, "get_edit_context");
  // The person moves t1 by hand while the agent works.
  await byHand(app, id, (project) => {
    project.clips.find((one) => one.id === "t1")!.start = 5;
  });
  // The agent deletes t1, which it read before the move: refused, nothing saved.
  const asked = await tool(app, "delete_clips", { clip_ids: ["t1"] });
  expect(asked.isError).toBe(true);
  expect(asked.content[0]!.text).toContain("clips t1 changed since you read it; nothing saved; refresh get_edit_context");
  expect(projectOf(app, id).clips.map((one) => one.id)).toEqual(["t1", "t2"]);
  // Deleting t2, which nobody touched: done, the hand edit kept.
  expect((await tool(app, "delete_clips", { clip_ids: ["t2"] })).isError).toBe(false);
  expect(projectOf(app, id).clips.map((one) => [one.id, one.start])).toEqual([["t1", 5]]);
  // Read again, it may change t1.
  await said(app, "get_edit_context");
  expect((await tool(app, "delete_clips", { clip_ids: ["t1"] })).isError).toBe(false);
});

// Nov 9, Marc's Mac: 14 agent writes in one turn refused as "revision conflict:
// expected 130, current 130", each naming something no person had touched.
test("the agent's own write, as it was saved, is what it knows: its next change to the same clip isn't a conflict with itself", async () => {
  const { app, id } = setUp("tools-own-write");
  await app.store.update(id, "test", (project) => {
    project.clips.push(clip({ id: "t1", type: "text", track: project.tracks[0]!.id, start: 0, duration: 30, text: "first" }));
    project.clips.push(clip({ id: "t2", type: "text", track: project.tracks[0]!.id, start: 60, duration: 30, text: "second" }));
  });
  await said(app, "get_edit_context");
  // Someone changes t2 by hand, so what the agent knows is no longer the project as it is.
  await byHand(app, id, (project) => {
    project.clips.find((one) => one.id === "t2")!.start = 90;
  });
  // Saving rounds numbers, as the engine's f32 fields do.
  const real = native();
  const before = useNative({
    ...real,
    projectPrepare(project, json) {
      const value = JSON.parse(json) as Project;
      for (const one of value.clips) if ("opacity" in one) one.opacity = Math.round(one.opacity * 100) / 100;
      return real.projectPrepare(project, JSON.stringify(value));
    },
  });
  try {
    expect((await tool(app, "update_clip", { clip_id: "t1", patch: { opacity: 0.123456 } })).isError).toBe(false);
    expect(clipOf(projectOf(app, id), "t1")).toMatchObject({ opacity: 0.12 });
    // The same clip again, with nothing read between: it's the agent's own, and it saves.
    expect((await tool(app, "update_clip", { clip_id: "t1", patch: { opacity: 0.5 } })).isError).toBe(false);
    expect(clipOf(projectOf(app, id), "t1")).toMatchObject({ opacity: 0.5 });
    // The hand edit is still unread: a change to t2 is refused.
    expect((await tool(app, "update_clip", { clip_id: "t2", patch: { opacity: 0.5 } })).content[0]!.text).toContain("clips t2 changed since you read it");
  } finally {
    useNative(before);
  }
});

test("Edit's own work on something (a file put in the cloud) doesn't stop the agent's next change to it; a person's does", async () => {
  const { app, id } = setUp("tools-background");
  await app.store.update(id, "test", (project) => {
    project.media.push(media({ id: "m1", name: "a.mp4", path: "/tmp/edit-test-a.mp4", kind: "video", duration: 10 }));
    project.clips.push(clip({ id: "t1", type: "text", track: project.tracks[0]!.id, start: 0, duration: 30, text: "first" }));
  });
  await said(app, "get_edit_context");
  // A cloud upload swaps the file in, and a background pass restyles the clip, while the agent works.
  await app.store.update(id, "cloud", (project) => {
    project.media[0]!.path = "/tmp/edit-test-b.mp4";
    clipOf(project, "t1")!.name = "named in the background";
  });
  expect((await tool(app, "update_clip", { clip_id: "t1", patch: { start: 10 } })).isError).toBe(false);
  expect(clipOf(projectOf(app, id), "t1")).toMatchObject({ start: 10, name: "named in the background" });
  expect(projectOf(app, id).media[0]!.path).toBe("/tmp/edit-test-b.mp4");
  // Moved by hand: the agent reads again before it changes it.
  await byHand(app, id, (project) => {
    clipOf(project, "t1")!.start = 20;
  });
  expect((await tool(app, "update_clip", { clip_id: "t1", patch: { start: 30 } })).content[0]!.text).toContain("clips t1 changed since you read it");
  expect(clipOf(projectOf(app, id), "t1")).toMatchObject({ start: 20 });
});

// Nov 8 audit (2b): revisions began from a random base at every start, so a
// plan the agent made before a restart was refused (13 on Marc's Mac in a day).
test("a plan made before a restart still applies after it", async () => {
  const { app, id, fixture: made } = setUp("tools-plan-restart");
  await app.store.update(id, "ui", (project) => {
    project.name = "renamed";
  });
  const shown = JSON.parse(await said(app, "get_edit_context")) as { rev: number };
  // The server starts again on the same folder.
  const restarted = createApp({ store: Store.open(made.home) });
  restarted.store.setActive(id);
  const operations = [{ op: "add", clip: { type: "solid", track: "v1", start: 0, duration: 30, fill: [0, 0, 0, 1] } }];
  const done = JSON.parse(await said(restarted, "apply_edit_plan", { base_rev: shown.rev, operations })) as Record<string, unknown>;
  expect(done).toMatchObject({ rev: shown.rev + 1, saved: true });
});

test("a plan saves once, dry runs save nothing, and a stale one is refused", async () => {
  const { app, id } = setUp("tools-plan");
  const operations = [
    { op: "add", as: "card", clip: { type: "solid", track: "v1", start: 0, duration: 60, fill: [0, 0, 0, 1] } },
    { op: "transition", kind: "dip", at: 30 },
  ];
  const dry = JSON.parse(await said(app, "apply_edit_plan", { base_rev: 1, operations, dry_run: true })) as Record<string, unknown>;
  expect(dry.saved).toBe(false);
  expect(dry.rev).toBe(1);
  expect(projectOf(app, id).clips).toEqual([]);
  const done = JSON.parse(await said(app, "apply_edit_plan", { base_rev: 1, operations })) as Record<string, unknown>;
  expect(done).toMatchObject({ rev: 2, saved: true, smoothing_started: [] });
  expect((done.audit as { issues: { kind: string }[] }).issues.map((issue) => issue.kind)).toEqual(["silent_transition"]);
  expect(projectOf(app, id).clips.length).toBe(2);
  expect(await refused(app, "apply_edit_plan", { base_rev: 1, operations })).toBe(
    "revision conflict: expected 1, current 2; nothing saved; refresh get_edit_context",
  );
  expect(await refused(app, "apply_edit_plan", { base_rev: 2, operations: [{ op: "blur_marks" }] })).toContain("separate media_masks tool");
  expect(await refused(app, "apply_edit_plan", { base_rev: 2, operations: [{ op: "nope" }] })).toBe(
    "operation 1: unknown op nope; use add, update, delete, keyframes, cover_cut_in, desktop, file_viewer, film_look, fill_frame, blur_bars, ease_vignettes, red_quote, annotate, call, transition, evidence_board, evidence_card, date_title, place_label, title_collage, desktop_profile, intro_captions, photo_inset, countdown, map_pin, split_screen, fast_forward, disclaimer, text_slam, timeline_bar, markers, both_ears, tidy_tracks; nothing saved",
  );
  expect(await refused(app, "apply_edit_plan", { operations })).toBe("base_rev is required");
  expect(await refused(app, "apply_edit_plan", { base_rev: 2, operations, review_frames: [-1] })).toBe(
    "give at most 24 nonnegative integer frames",
  );
  // Review frames render after the save; a frame past the end is said in the report.
  const reviewed = await tool(app, "apply_edit_plan", { base_rev: 2, operations: [{ op: "tidy_tracks" }], review_frames: [500] });
  expect(reviewed.isError).toBe(false);
  expect(JSON.parse(reviewed.content[0]!.text!).review_error).toBe("a review frame is past the timeline's end");
  const review = JSON.parse(await said(app, "review_edit")) as Record<string, unknown>;
  expect(Object.keys(review)).toEqual(["audit", "rev", "smoothing", "subtitle_coverage"]);
});

test("a board's shutter comes in with the plan, saved once with it", async () => {
  const { app, id, fixture } = setUp("tools-board");
  const photo = `${fixture.dir}/photo.png`;
  // A tiny PNG as the photo's media (only its size matters here).
  write(photo, "not really a png");
  await fixture.store.update(id, "test", (project) => {
    project.media.push({ id: "m1", name: "photo.png", path: photo, kind: "image", duration: 30, width: 1200, height: 900, fps: 0, has_audio: false });
  });
  const result = JSON.parse(
    await said(app, "apply_edit_plan", {
      base_rev: 2,
      operations: [{ op: "evidence_board", start: 30, items: [{ media: "m1", label: "the note", at: 60 }] }],
    }),
  ) as Record<string, unknown>;
  expect(result.rev).toBe(3);
  const project = projectOf(app, id);
  const shutter = project.media.find((own) => own.name.startsWith("shutter-"))!;
  expect(shutter.markers).toEqual([{ time: 0.085, name: "hit" }]);
  const own = project.clips.find((clip) => clip.name === "Evidence board · shutter")!;
  // No speech to measure: about where it sits on a typical edit.
  expect(own).toMatchObject({ type: "audio", media: shutter.id, volume_db: -14, start: 60 - 3 });
});

test("a bundled sound lands its hit on each time asked, never on A1", async () => {
  const { app, id } = setUp("tools-sfx");
  expect(await refused(app, "add_sound_effect", { sound: "boom", times: [1] })).toBe("no sound boom; use one of shutter, whoosh-3");
  expect(await refused(app, "add_sound_effect", { sound: "shutter" })).toBe("give times (timeline seconds), frames (timeline frames) or markers (names)");
  expect(await said(app, "add_sound_effect", { sound: "shutter", times: [2, 0.05], volume_db: -6 })).toBe(
    "placed shutter at 2.00s, 0.05s (replacing 0 already near those times)",
  );
  const project = projectOf(app, id);
  const placed = project.clips.filter((clip) => clip.name === "shutter");
  expect(placed.map((clip) => [clip.start, clip.duration])).toEqual([
    [57, 5],
    [0, 4],
  ]);
  expect(placed.every((clip) => clip.track !== project.tracks.find((track) => track.kind === "audio")!.id)).toBe(true);
  // Again on the same time: the old one gives way.
  expect(await said(app, "add_sound_effect", { sound: "shutter", times: [2] })).toBe(
    "placed shutter at 2.00s (replacing 1 already near those times)",
  );
  expect(fs.existsSync(`${fixture!.home}/sfx`)).toBe(true);
});

test("batch accepts Edit's qualified tool names and still enforces batch restrictions", async () => {
  const { app, id } = setUp("tools-qualified");
  const result = await tool(app, "batch", {
    calls: [
      { tool: "mcp__edit__add_clip", args: { clip: { type: "text", text: "Hi", start: 0, duration: 30 } } },
      { tool: "mcp__edit__set_keyframes", args: { clip_id: "$1", param: "opacity", keyframes: [{ frame: 0, value: 0 }] } },
      { tool: "mcp__edit__export" },
    ],
  });
  expect(result.isError).toBe(true);
  expect(result.content[1]!.text).toContain("set opacity keyframes on " + projectOf(app, id).clips[0]!.id);
  expect(result.content[2]!.text).toContain("export can't run in a batch");
  expect(await refused(app, "batch", { calls: [{ tool: "mcp__other__add_clip" }] })).toContain("unknown tool");
});

test("a batch runs calls in order, fills in $N, and stops at the first failure", async () => {
  const { app, id } = setUp("tools-batch");
  const result = await tool(app, "batch", {
    calls: [
      { tool: "add_clip", args: { clip: { type: "text", text: "Hi", start: 0, duration: 30 } } },
      { tool: "set_keyframes", args: { clip_id: "$1", param: "opacity", keyframes: [{ frame: 0, value: 0 }] } },
      { tool: "export" },
      { tool: "tidy_tracks" },
    ],
  });
  // A call refused fails the batch (#109): what ran stays, and the last line sums it up.
  expect(result.isError).toBe(true);
  const texts = result.content.map((item) => item.text);
  const added = projectOf(app, id).clips[0]!.id;
  expect(texts).toEqual([
    `[1] add_clip: added clip ${added}`,
    `[2] set_keyframes: set opacity keyframes on ${added}`,
    "[3] export: FAILED: export can't run in a batch; call it on its own",
    "stopped; calls 4 to 4 didn't run",
    "2 applied, 1 refused, 1 didn't run: [3] export: export can't run in a batch; call it on its own",
  ]);
  const going = await tool(app, "batch", {
    keep_going: true,
    calls: [{ tool: "update_clip", args: { clip_id: "$2" } }, { tool: "tidy_tracks" }],
  });
  expect(going.isError).toBe(true);
  expect(going.content.map((item) => item.text)).toEqual([
    "[1] update_clip: FAILED: $2: there's no earlier call 2",
    "[2] tidy_tracks: moved 0 clip(s) down, removed 0 empty track(s); clips and empty tracks this turn didn't add or change were left where they were (move_others: true packs the whole edit)",
    "1 applied, 1 refused: [1] update_clip: $2: there's no earlier call 2",
  ]);
  // Every call failed: the batch did.
  expect(await refused(app, "batch", { calls: [{ tool: "nope" }] })).toBe("[1] nope: FAILED: unknown tool nope");
  expect(await refused(app, "batch", {})).toBe("calls must be a list");
});

test("a clip moved onto another's on its track is refused with a free track to put it on", async () => {
  const { app, id, fixture } = setUp("tools-overlap");
  await fixture.store.update(id, "test", (project) => {
    project.media.push({ id: "m1", name: "riser.wav", path: "/x/riser.wav", kind: "audio", duration: 10, width: 0, height: 0, fps: 0, has_audio: true });
    const [a1, a2] = project.tracks.filter((track) => track.kind === "audio").map((track) => track.id);
    project.clips.push(clip({ id: "s1", track: a1!, start: 0, duration: 60, type: "audio", media: "m1" }));
    project.clips.push(clip({ id: "s2", track: a2!, start: 100, duration: 60, type: "audio", media: "m1" }));
  });
  const project = projectOf(app, id);
  const [a1, a2] = project.tracks.filter((track) => track.kind === "audio").map((track) => track.id);
  const result = await tool(app, "batch", {
    keep_going: true,
    calls: [
      { tool: "update_clip", args: { clip_id: "s2", patch: { track: a1, start: 30 } } },
      { tool: "update_clip", args: { clip_id: "s1", patch: { volume_db: -3 } } },
    ],
  });
  expect(result.isError).toBe(true);
  const last = result.content.at(-1)!.text!;
  expect(last).toStartWith("1 applied, 1 refused: [1] update_clip: clips s1 and s2 overlap on track A1");
  expect(last).toContain(`(track ${a2}, A2, is free there: {"track": "${a2}"} on s2)`);
  expect(clipOf(projectOf(app, id), "s2")!.track).toBe(a2!);
  // No track free there: one of its own.
  expect(await said(app, "update_clip", { clip_id: "s2", patch: { start: 0, track: "new" } })).toStartWith("updated s2");
  expect(clipOf(projectOf(app, id), "s2")!.track).not.toBe(a2!);
});

test("a media id a clean replaced since goes on with the copy that took its place, and says so (#110)", async () => {
  const { app, id, fixture } = setUp("tools-replaced");
  await fixture.store.update(id, "test", (project) => {
    project.media.push({ id: "m6", name: "a.mp4", path: "/x/a.mp4", kind: "video", duration: 60, width: 1920, height: 1080, fps: 30, has_audio: true });
    project.media.push({ id: "m9", name: "a (cleaned x).mp4", path: "/x/a2.mp4", kind: "video", duration: 60, width: 1920, height: 1080, fps: 30, has_audio: true, cleaned_from: "m6", replaced: ["m7", "m8"] });
  });
  const v1 = projectOf(app, id).tracks[0]!.id;
  const result = await tool(app, "add_clip", { clip: { type: "video", media: "m8", track: v1, start: 0, duration: 30, source_in: 1 } });
  expect(result.isError).toBe(false);
  expect(result.content.map((one) => one.text)).toEqual([expect.stringMatching(/^added clip c\d+$/u), "(m8 was replaced by m9; used m9)"]);
  expect(projectOf(app, id).clips.map((one) => (one as { media?: string }).media)).toEqual(["m9"]);
  // A refusal says it too; ids still in the project stay as given.
  expect(await refused(app, "add_clip", { clip: { type: "video", media: "m7", track: v1, start: 0, duration: 30 } })).toEndWith("(m7 was replaced by m9; used m9)");
  expect(await said(app, "add_clip", { clip: { type: "video", media: "m6", track: v1, start: 60, duration: 30 } })).toMatch(/^added clip c\d+$/u);
});

test("a sound placed on a silent stretch of its file is said as it's placed or moved, and in the audit (#108)", async () => {
  const { app, id, fixture } = setUp("tools-silent");
  const file = `${fixture.dir}/riser.wav`;
  write(file, "not really a wav");
  // Its waveform as media.ts makes it: 2 s of silence, 1 s heard, 1 s of silence (one byte per 10 ms).
  const peaks = app.media.paths(file).peaks;
  fs.mkdirSync(peaks.replace(/\/[^/]+$/u, ""), { recursive: true });
  fs.writeFileSync(peaks, new Uint8Array([...new Array(200).fill(3), ...new Array(100).fill(180), ...new Array(100).fill(0)]));
  await fixture.store.update(id, "test", (project) => {
    project.media.push({ id: "m1", name: "riser.wav", path: file, kind: "audio", duration: 4, width: 0, height: 0, fps: 0, has_audio: true });
  });
  const a1 = projectOf(app, id).tracks.find((track) => track.kind === "audio")!.id;
  const added = await said(app, "add_clip", { clip: { type: "audio", media: "m1", track: a1, start: 0, duration: 30, source_in: 0.5, volume_db: 0, speed: 1 } });
  const clipId = /^added clip (c\d+)/u.exec(added)![1]!;
  expect(added).toContain(`warning: ${clipId} plays nothing (peak -77 dBFS)`);
  expect(added).toContain("the file is heard from 2.00 s to 3.00 s: move source_in into that (update_clip)");
  expect((await silentSounds(app, projectOf(app, id))).map((one) => one.clip)).toEqual([clipId]);
  // Moved into where it's heard: nothing said.
  expect(await said(app, "update_clip", { clip_id: clipId, patch: { source_in: 2 } })).not.toContain("warning");
  expect(await silentSounds(app, projectOf(app, id))).toEqual([]);
  expect(await said(app, "update_clips", { clip_ids: [clipId], patch: { source_in: 3 } })).toContain(`warning: ${clipId} plays nothing (peak none)`);
});

test("update_clip says when a clip's linked picture or sound kept its own timing", async () => {
  const { app, id, fixture } = setUp("tools-linked");
  await fixture.store.update(id, "test", (project) => {
    project.media.push({ id: "m1", name: "b.mp4", path: "/x/b.mp4", kind: "video", duration: 600, width: 1920, height: 1080, fps: 30, has_audio: true });
    project.clips.push(clip({ id: "pic", track: "v1", start: 0, duration: 300, type: "video", media: "m1", source_in: 10, link: "l1" }));
    project.clips.push(clip({ id: "snd", track: "a4", start: 0, duration: 300, type: "audio", media: "m1", source_in: 10, link: "l1" }));
  });
  // The Mac's check, Nov 11: a kept clip lengthened in picture left its sound, which is what Scribe hears.
  expect(await said(app, "update_clip", { clip_id: "pic", patch: { duration: 600 } })).toEndWith("(its linked snd kept its own duration: patch it too, or use set_in_out or extend_clip, which move both)");
  expect(await said(app, "update_clip", { clip_id: "pic", patch: { opacity: 0.5 } })).not.toContain("its linked");
});

test("a cut-in is covered in one call, its card gone and its voice-over on A1", async () => {
  const { app, id, fixture } = setUp("tools-cutin");
  await fixture.store.update(id, "test", (project) => {
    project.media.push({ id: "m1", name: "b.mp4", path: "/x/b.mp4", kind: "video", duration: 600, width: 1920, height: 1080, fps: 30, has_audio: true });
    project.media.push({ id: "vo", name: "vo.wav", path: "/x/vo.wav", kind: "audio", duration: 20, width: 0, height: 0, fps: 0, has_audio: true });
    project.clips.push(clip({ id: "card", track: "v1", start: 300, duration: 300, type: "solid", fill: [0, 0, 0, 1], link: "l9" }));
    project.clips.push(clip({ id: "words", track: "v2", start: 300, duration: 300, type: "text", text: "The building.", link: "l9" }));
    project.clips.push(clip({ id: "voice", track: "a5", start: 300, duration: 300, type: "audio", media: "vo", name: "Voice-over" }));
    project.script = { blocks: [{ kind: "narration", text: "The building.", clip: "card", voiceover: "voice" }] };
  });
  const report = JSON.parse(
    await said(app, "cover_cut_in", { cut_in: 1, shots: [{ media: "m1", source_in: 10 }, { media: "m1", source_in: 100, at: 15 }] }),
  ) as Record<string, unknown>;
  expect(report).toMatchObject({
    cut_in: 1,
    span: [10, 20],
    removed_card_and_words: ["card", "words"],
    voiceover: { clip: "voice", moved_to_a1: true },
    smoothing_started: [],
  });
  const project = projectOf(app, id);
  expect(clipOf(project, "voice")).toMatchObject({ track: "a4", color: "purple" });
  // Two moments dissolve: the first runs 12 frames on under the second, which fades in on the track above.
  const shots = project.clips.filter((own) => own.name?.startsWith("Cut-in 1 · B-roll:"));
  expect(shots.map((own) => [own.start, own.duration, own.fade_in, own.fade_out])).toEqual([
    [300, 162, 0, 0],
    [450, 150, 12, 0],
  ]);
  const level = (track: string) => project.tracks.findIndex((own) => own.id === track);
  expect(level(shots[1]!.track)).toBeGreaterThan(level(shots[0]!.track));
  // No vertical drop unless asked for (the team isn't a fan of it).
  expect(report.vertical_drop).toBeNull();
  expect(await refused(app, "cover_cut_in", { cut_in: 2, shots: [{ media: "m1", source_in: 0 }] })).toBe("cut_in is 1 to 1");
  expect(await refused(app, "cover_cut_in", { cut_in: 1 })).toBe("arguments: missing field `shots`");
  expect(await refused(app, "cover_cut_in", { cut_in: 1, shots: [{ media: "m1", source_in: 597 }] })).toBe(
    "shot 1: m1 runs out at 600.00 s; from 597.00 s at 0.8× this shot needs 8.00 s of it",
  );
});

test("cover_cut_in refuses a shot the story hasn't reached yet, and places one it has (#103)", async () => {
  // Where the intro ends is the engine's (sections): on the real addon only.
  const addon = findAddon();
  if (addon === null) return;
  const { app, id, fixture } = setUp("tools-cutin-ahead");
  const before = useNative(wrap(require(addon) as Native));
  try {
  await fixture.store.update(id, "test", (project) => {
    project.media.push({ id: "m1", name: "b.mp4", path: "/x/b.mp4", kind: "video", duration: 600, width: 1920, height: 1080, fps: 30, has_audio: true });
    project.clips.push(clip({ id: "card", track: "v1", start: 300, duration: 300, type: "solid", fill: [0, 0, 0, 1] }));
    // Case 2's footage (200–260 s of b.mp4) plays at 100 s, with its sound.
    project.clips.push(clip({ id: "case2", track: "v1", start: 3000, duration: 1800, type: "video", media: "m1", source_in: 200 }));
    project.clips.push(clip({ id: "case2-sound", track: project.tracks.find((own) => own.kind === "audio")!.id, start: 3000, duration: 1800, type: "audio", media: "m1", source_in: 200 }));
    project.script = { blocks: [{ kind: "narration", text: "The building.", clip: "card" }, { kind: "footage", label: "Case 2", url: "", file: "case2", clip: "case2", media: "m1", start: 200, end: 260 }] } as unknown as Project["script"];
  });
  expect(await refused(app, "cover_cut_in", { cut_in: 1, shots: [{ media: "m1", source_in: 10 }, { media: "m1", source_in: 210, at: 15 }] })).toBe(
    "shot 2 (shot 2) shows Case 2, which only plays at 1:40: a cut-in shows what the video has reached (an earlier moment, a photo, a graphic), never what's still to come. Nothing placed",
  );
  expect(projectOf(app, id).clips.some((own) => own.name?.startsWith("Cut-in 1 · B-roll:"))).toBe(false);
  await said(app, "cover_cut_in", { cut_in: 1, shots: [{ media: "m1", source_in: 10 }, { media: "m1", source_in: 100, at: 15 }] });
  expect(projectOf(app, id).clips.filter((own) => own.name?.startsWith("Cut-in 1 · B-roll:")).length).toBe(2);
  } finally {
    useNative(before);
  }
});

test("export starts through the exports with the default path, and says a subtitled video goes to Drive", async () => {
  const { app, id } = setUp("tools-export");
  const started: unknown[] = [];
  app.exports = {
    start: async (_store, _library, project, options, path) => {
      started.push({ id: project.id, format: options.format, path });
      return `${path}.mp4`;
    },
    cancel: () => false,
    running: () => false,
    exported: () => false,
  };
  hooks.defaultExportPath = (_store, project) => `/tmp/${project.name}`;
  expect(await said(app, "export")).toBe("export started → /tmp/tools.mp4");
  // A name goes in the exports' folder; anywhere else is refused (the audit, Oct 23).
  expect(await said(app, "export", { path: "out", options: { format: "prores" } })).toBe("export started → /tmp/out.mp4");
  expect(started).toEqual([
    { id, format: "h264", path: "/tmp/tools" },
    { id, format: "prores", path: "/tmp/out" },
  ]);
  expect(await refused(app, "export", { path: "~/Library/LaunchAgents/x" })).toContain("exports go in /tmp");
  expect(await refused(app, "export", { options: { format: "avi" } })).toBe(
    "export options: unknown variant `avi`, expected one of `h264`, `hevc`, `prores`, `gif`, `wav`, `mp3`, `png`",
  );
  hooks.waitForSmoothing = async () => false;
  expect(await refused(app, "export", { options: { wait_for_smoothing: true } })).toBe(
    "optional optical flow is still running; export the current timeline with wait_for_smoothing false or wait for it to finish",
  );
});

test("extend_clip plays a clipped word to its end and on to the pause, and the rest of the timeline moves on", async () => {
  // Mom Leaves 5 Kids: "I know." cut 0.1 s short, with "I'm" already under way after it.
  const { app, id, fixture } = setUp("extend");
  const path = `${fixture.dir}/bodycam.mp4`;
  write(path, "");
  write(
    app.media.paths(path).transcript,
    JSON.stringify({
      model: "scribe_v2",
      language: "eng",
      words: [
        { text: "I", start: 9.0, end: 9.1, speaker: "speaker_0" },
        { text: "know.", start: 9.12, end: 9.4, speaker: "speaker_0" },
        { text: "I'm", start: 9.35, end: 9.6, speaker: "speaker_0" },
        { text: "Okay.", start: 20.0, end: 20.4, speaker: "speaker_1" },
      ],
    }),
  );
  await fixture.store.update(id, "test", (project) => {
    project.media.push(media({ id: "m", name: "bodycam.mp4", path, kind: "video", duration: 60, width: 1920, height: 1080, fps: 30, has_audio: true }));
    const [v1, , , a1] = project.tracks.map((track) => track.id);
    project.clips.push(
      clip({ id: "pa", track: v1, start: 0, duration: 279, type: "video", media: "m", source_in: 0, link: "la" }),
      clip({ id: "sa", track: a1, start: 0, duration: 279, type: "audio", media: "m", source_in: 0, link: "la" }),
      clip({ id: "pb", track: v1, start: 279, duration: 60, type: "video", media: "m", source_in: 19.5, link: "lb" }),
      clip({ id: "sb", track: a1, start: 279, duration: 60, type: "audio", media: "m", source_in: 19.5, link: "lb" }),
    );
  });
  const reply = JSON.parse(await said(app, "extend_clip")) as { cuts: Record<string, unknown>[]; then?: string };
  expect(reply.cuts.map((cut) => [cut.clip, cut.side])).toEqual([["sa", "out"]]);
  const project = projectOf(app, id);
  // To "I'm"'s end and a beat: 9.65 s of source, so 290 frames.
  expect([clipOf(project, "pa")!.duration, clipOf(project, "sa")!.duration]).toEqual([290, 290]);
  expect([clipOf(project, "pb")!.start, clipOf(project, "sb")!.start]).toEqual([290, 290]);
  expect(reply.then).toContain("add_subtitles over each span (6.30–");
  expect(await said(app, "extend_clip")).toBe("no cut clips a word");
});

test("a bodycam intro past 40 s is flagged; an interrogation's isn't", () => {
  const p = newProject("p", "t", { width: 1920, height: 1080, fps: 30 });
  p.style = "bodycam";
  expect(introLong(p, [[0, 30 * 30], [36 * 30, 50 * 30]]).map((issue) => (issue as { teaser_seconds: number }).teaser_seconds)).toEqual([44]);
  // A cut-in between the teasers isn't counted: 20 s + 18 s of teasers.
  expect(introLong(p, [[0, 20 * 30], [45 * 30, 63 * 30]])).toEqual([]);
  expect(introLong(p, [[0, 28 * 30]])).toEqual([]);
  // A script's teasers are played as written.
  p.script = { blocks: [{ kind: "footage", media: "m1", start: 5, end: 7 }] } as unknown as Project["script"];
  expect(introLong(p, [[0, 30 * 30], [36 * 30, 50 * 30]])).toEqual([]);
  p.script = undefined;
  p.style = "interrogation";
  expect(introLong(p, [[0, 90 * 30]])).toEqual([]);
});

test("a bodycam intro that doesn't end on the arrest is flagged, naming the arrest line", () => {
  const p = newProject("p", "t", { width: 1920, height: 1080, fps: 30 });
  p.style = "bodycam";
  p.media.push({ id: "m1", path: "/x.mp4", name: "x.mp4", kind: "video", duration: 100, width: 1920, height: 1080, fps: 30, has_audio: true } as Project["media"][number]);
  const track = p.tracks.find((one) => one.kind === "audio")!.id;
  p.clips.push({ id: "a1", type: "audio", track, start: 0, duration: 300, media: "m1", source_in: 0, speed: 1, volume_db: 0, name: "Teaser", color: "green", fade_in: 0, fade_out: 0, keyframes: {} } as Project["clips"][number]);
  const words = (text: string, at: number) => text.split(" ").map((word, index) => ({ text: word, start: at + index * 0.3, end: at + index * 0.3 + 0.25 }));
  const heard = new Map([["m1", { words: [...words("it will be the worst nightmare", 5), ...words("you're under arrest for risk of injury", 60)] } as unknown as Transcript]]);
  const issues = introWithoutArrest(p, heard, [[0, 300]]) as { kind: string; arrest: { at_seconds: number } }[];
  expect(issues.map((issue) => [issue.kind, issue.arrest.at_seconds])).toEqual([["intro_no_arrest", 60]]);
  // Ending on it: nothing to say.
  heard.set("m1", { words: words("you're under arrest for risk of injury", 6) } as unknown as Transcript);
  expect(introWithoutArrest(p, heard, [[0, 300]])).toEqual([]);
  // An edit with a script: the script decides where its intro ends.
  heard.set("m1", { words: [...words("it will be the worst nightmare", 5), ...words("you're under arrest for risk of injury", 60)] } as unknown as Transcript);
  p.script = { blocks: [{ kind: "footage", media: "m1", start: 5, end: 7 }] } as unknown as Project["script"];
  expect(introWithoutArrest(p, heard, [[0, 300]])).toEqual([]);
});

test("a bodycam edit with fewer Windows screens than one per six cut-ins is flagged", () => {
  const p = newProject("p", "t", { width: 1920, height: 1080, fps: 30 });
  p.style = "bodycam";
  p.script = { blocks: Array.from({ length: 13 }, (_, index) => ({ kind: "narration", text: `cut-in ${index + 1}` })) } as unknown as Project["script"];
  expect(windowsUnderused(p).map((issue) => (issue as { at_least: number }).at_least)).toEqual([2]);
  for (const name of ["Cut-in 3 · Desktop · Notepad", "Cut-in 9 · Desktop · Photo Viewer · a.jpg"]) p.clips.push({ id: name, name, type: "text", track: p.tracks[0]!.id, start: 0, duration: 10 } as unknown as Project["clips"][number]);
  expect(windowsUnderused(p)).toEqual([]);
});

test("a bodycam Windows screen with fewer than three windows is flagged", () => {
  const p = newProject("p", "t", { width: 1920, height: 1080, fps: 30 });
  p.style = "bodycam";
  const add = (name: string) => p.clips.push({ id: name, name, type: "text", track: p.tracks[0]!.id, start: 10, duration: 10 } as unknown as Project["clips"][number]);
  for (const name of ["Cut-in 2 · Desktop · Notepad", "Cut-in 2 · Desktop · Notepad note 1", "Cut-in 2 · Desktop · wallpaper"]) add(name);
  for (const name of ["Cut-in 6 · Desktop · Notepad", "Cut-in 6 · Desktop · Photo Viewer · a.jpg", "Cut-in 6 · Desktop · Video Player · b.mp4"]) add(name);
  expect(desktopsSparse(p).map((issue) => [(issue as { desktop: string }).desktop, (issue as { windows: number }).windows])).toEqual([["Cut-in 2 · Desktop", 1]]);
});

test("a File Viewer under 4 s and an outro charges screen under 5 s are flagged", () => {
  // Loop 5's Mom & Teen: Basma's File Viewer 3 s, her charges cut to 3.6 s (JJ: "people can barely read what it is").
  const p = newProject("p", "t", { width: 1920, height: 1080, fps: 30 });
  const add = (name: string, type: string, start: number, duration: number) =>
    p.clips.push({ id: `${name}@${start}`, name, type, track: p.tracks[0]!.id, start, duration } as unknown as Project["clips"][number]);
  add("File Viewer", "video", 100, 90);
  add("File Viewer", "video", 300, 150);
  // Two screens in the outro: one 3.6 s, one of two texts together 12 s.
  // Basma's crossfades into Hanan's over 10 frames (R2): still two screens.
  add("Outro · Basma charges text", "text", 1000, 120);
  add("Outro · Hanan charges", "text", 1110, 200);
  add("Outro · Hanan charges text", "text", 1200, 270);
  add("Cliffhanger", "text", 500, 60);
  const short = graphicsShort(p, [900, 1500]) as { start: number; seconds: number; at_least: number }[];
  expect(short.map((issue) => [issue.start, issue.seconds, issue.at_least])).toEqual([[100, 3, 4], [1000, 4, 5]]);
  expect(graphicsShort(p, null).length).toBe(1);
});

test("a cut-in covered again keeps its span from the footage either side, not its voice-over's", async () => {
  // E3, Nov 1: the second cover read the span from the voice-over (its card gone), 8 frames late at each end.
  const { app, id, fixture } = setUp("tools-cutin-again");
  await fixture.store.update(id, "test", (project) => {
    project.media.push({ id: "m1", name: "b.mp4", path: "/x/b.mp4", kind: "video", duration: 600, width: 1920, height: 1080, fps: 30, has_audio: true });
    project.media.push({ id: "vo", name: "vo.wav", path: "/x/vo.wav", kind: "audio", duration: 20, width: 0, height: 0, fps: 0, has_audio: true });
    // The footage either side, the card with a breath (8 frames) round its voice-over.
    project.clips.push(clip({ id: "before", track: "v1", start: 0, duration: 300, type: "video", media: "m1", link: "f1" }));
    project.clips.push(clip({ id: "after", track: "v1", start: 600, duration: 300, type: "video", media: "m1", source_in: 200, link: "f2" }));
    project.clips.push(clip({ id: "card", track: "v1", start: 300, duration: 300, type: "solid", fill: [0, 0, 0, 1], link: "l9" }));
    project.clips.push(clip({ id: "voice", track: "a5", start: 308, duration: 284, type: "audio", media: "vo", name: "Voice-over" }));
    project.script = { blocks: [{ kind: "narration", text: "The building.", clip: "card", voiceover: "voice" }] };
  });
  const shots = [{ media: "m1", source_in: 10 }, { media: "m1", source_in: 100, at: 15 }];
  expect(JSON.parse(await said(app, "cover_cut_in", { cut_in: 1, shots }))).toMatchObject({ span: [10, 20] });
  expect(JSON.parse(await said(app, "cover_cut_in", { cut_in: 1, shots: [{ media: "m1", source_in: 30, at: 10 }, { media: "m1", source_in: 120, at: 15 }] }))).toMatchObject({ span: [10, 20] });
});

test("wait waits once for background work and says what's left", async () => {
  const { app, id } = setUp("wait");
  expect(await said(app, "wait", {})).toBe("nothing of that is running: go on");
  // A map shot rendering, done half a second in.
  progress.begin("map", id, "k", 10);
  setTimeout(() => progress.end("map", id, "k"), 500);
  expect(await said(app, "wait", { for: ["map"], at_most: 5 })).toMatch(/^done \(waited [01] s; it was a map shot rendering: done in about \d+ min\)$/);
  // Still running at the limit: what's left, and to go on. Its second waited on the test's clock, not the real one.
  const real = { ...progress.timing };
  let clock = real.now();
  progress.timing.now = () => clock;
  progress.timing.sleep = async (ms: number) => {
    clock += ms;
  };
  try {
    progress.begin("smooth", id, "c1");
    // Its estimate is learned from the smoothing done before it in the same run (about 3 min with none).
    expect(await said(app, "wait", { for: ["smooth"], at_most: 1 })).toMatch(/^still running after 1 s: a clip smoothing: done in about \d+ (s|min)\. Go on/);
    progress.end("smooth", id, "c1", false);
  } finally {
    Object.assign(progress.timing, real);
  }
  // The edit's reads say what's still running, and how long it has left.
  progress.begin("watch", id, "watch");
  expect(await said(app, "review_edit", {})).toContain('"background":"the watcher: done in about');
  progress.end("watch", id, "watch", false);
});

test("wait waits on the removal of burned-in text too, asked for or by default (#98)", async () => {
  // Dec 4: "Edit doesn't let me wait on renders, the removal or the scan, so I'll pick this up from your next message".
  const { app, id, fixture } = setUp("wait-clean");
  const key = jobs.begin(fixture.home, "clean", id, { fraction: 0.4, percent: 40 }, "", "removing");
  setTimeout(() => jobs.end(fixture.home, key), 300);
  expect(await said(app, "wait", { for: ["clean"], at_most: 5 })).toMatch(/^done \(waited [01] s; it was removing burned-in text \(removing\) 40%\)$/u);
  // Not asked for by name: waited on all the same.
  jobs.begin(fixture.home, "clean", id, { fraction: 0.5, percent: 50 }, "", "removing");
  setTimeout(() => jobs.settle(fixture.home, key, "failed", { error: "stopped" }), 300);
  expect(await said(app, "wait", { at_most: 5 })).toMatch(/^done \(waited [01] s; it was removing burned-in text \(removing\) 50%\)$/u);
  // Only what was asked for: a removal isn't a map shot.
  jobs.begin(fixture.home, "clean", id, { fraction: 0.5 }, "", "removing");
  expect(await said(app, "wait", { for: ["map"] })).toBe("nothing of that is running: go on");
  jobs.end(fixture.home, key);
});

test("a link is waited on a minute at a time, the person told how far it is, and its time never guessed", async () => {
  // Nov 11 on a Mac: the agent told the person "about 10 min" (the guess for a link) and waited 300 s in one call.
  const { app, id } = setUp("wait-link");
  const real = { ...progress.timing };
  let clock = 0;
  progress.timing.now = () => clock;
  progress.timing.sleep = async (ms: number) => {
    clock += ms;
  };
  try {
    progress.begin("link", id, "l");
    progress.stage("link", id, "l", "download", "downloading YouTube video abc");
    expect(await said(app, "review_edit", {})).toContain(`"background":"a link downloading YouTube video abc. Tell the person in one short line what it's doing now`);
    expect(await said(app, "wait", { for: ["link"], at_most: 300 })).toBe(`still running after 60 s: a link downloading YouTube video abc. ${progress.LINK_WAIT}`);
    expect(clock).toBe(60_000);
    // Measured: 100 MB in 10 s, so 600 MB more in a minute.
    progress.stage("link", id, "l", "download", "downloading “Raid”: 100 MB of 800 MB, 12%", 100e6, 800e6);
    clock = 70_000;
    progress.stage("link", id, "l", "download", "downloading “Raid”: 200 MB of 800 MB, 25%", 200e6, 800e6);
    expect(progress.summary(id, ["link"])).toBe("a link downloading “Raid”: 200 MB of 800 MB, 25%: done in about 1 min");
  } finally {
    progress.end("link", id, "l", false);
    Object.assign(progress.timing, real);
  }
});

test("wait caps at 240 s so long waits don't expire Anthropic's 5-minute prompt cache", async () => {
  const { app, id } = setUp("wait-cache-cap");
  const real = { ...progress.timing };
  let clock = 0;
  progress.timing.now = () => clock;
  progress.timing.sleep = async (ms: number) => {
    clock += ms;
  };
  try {
    progress.begin("export", id, "exp");
    expect(await said(app, "wait", { for: ["export"], at_most: 600 })).toMatch(/^still running after 240 s:/);
    expect(clock).toBe(240_000);
  } finally {
    progress.end("export", id, "exp", false);
    Object.assign(progress.timing, real);
  }
});

test("a plan's audit gives the issues where it worked and counts the rest, so a long edit's context isn't filled by the whole audit after every plan", async () => {
  const { changedSpan, scopedAudit } = await import("../src/edit_tools.ts");
  const before = new Map<string, [number, number, string]>([["a", [0, 100, "a"]], ["b", [1000, 1100, "b"]], ["gone", [2000, 2050, "g"]]]);
  const after = new Map<string, [number, number, string]>([["a", [0, 100, "a"]], ["b", [1000, 1200, "b2"]], ["new", [1150, 1300, "n"]]]);
  expect(changedSpan(before, after)).toEqual([1000, 2050]);
  expect(changedSpan(before, before)).toBeNull();
  const audit = { clips: 3, issues: [{ kind: "cut_mid_word", at: 1040 }, { kind: "note_link_unused", start: 10 }, { kind: "note_link_unused", start: 5000 }, { kind: "horror_look_missing" }, { kind: "picture_gap", start: 2060, end: 2090 }] };
  const scoped = scopedAudit(audit, [1000, 2050], 30);
  expect((scoped.issues as { kind: string }[]).map((issue) => issue.kind)).toEqual(["cut_mid_word", "picture_gap"]);
  expect(scoped.elsewhere).toEqual({ note_link_unused: 2, horror_look_missing: 1 });
  expect(scoped.clips).toBe(3);
  // Nothing changed (a plan of no-ops): all counted.
  expect((scopedAudit(audit, null, 30).issues as unknown[]).length).toBe(0);
});

test("a look past a file's end says how long the file is, not that it couldn't decode", async () => {
  // Nov 9: 55–160 s asked of a 53 s range imported from 0:27–1:20 of its video ("failed to fill whole buffer").
  const { app, id } = setUp("look-past-end");
  await app.store.update(id, "test", (project) => {
    project.media.push(media({ id: "m10", name: "range.mp4", path: "/nowhere/range.mp4", kind: "video", duration: 53.05 }));
  });
  const said = await refused(app, "look_at_media", { media_id: "m10", start: 55, end: 160 });
  expect(said).toContain("m10 is 53.05 s long");
  expect(said).toContain("an imported range starts at 0");
});

test("a reference is studied frame by frame: every frame of a stretch, sheet after sheet, and frames at full size", async () => {
  // Sphe, Nov 12: "we need to ensure it can see every tiny element".
  const addon = findAddon();
  if (addon === null) return;
  const { app, id, fixture } = setUp("study-frames");
  const before = useNative(wrap(require(addon) as Native));
  try {
    const clip = `${fixture.home}/reference.mp4`;
    expect(Bun.spawnSync(["ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=size=1280x720:rate=30:duration=5", "-c:v", "libx264", "-pix_fmt", "yuv420p", clip]).exitCode).toBe(0);
    await app.store.update(id, "test", (project) => {
      project.media.push(media({ id: "ref", name: "reference.mp4", path: clip, kind: "video", duration: 5, width: 1280, height: 720, fps: 30 }));
    });
    const images = (result: Awaited<ReturnType<typeof tool>>) => result.content.filter((one) => one.type === "image").length;
    const words = (result: Awaited<ReturnType<typeof tool>>) => result.content.filter((one) => one.type === "text").map((one) => one.text).join("\n");
    // Half a second, every frame: 30–45, twelve to a sheet.
    const half = await tool(app, "look_at_media", { media_id: "ref", start: 1, end: 1.52, every_frame: true });
    expect(half.isError, words(half)).toBe(false);
    expect(images(half)).toBe(2);
    expect(words(half)).toContain("every frame, 30–41");
    expect(words(half)).toContain("every frame, 42–45");
    // The whole clip is more than a look shows: where to carry on is said.
    const whole = await tool(app, "look_at_media", { media_id: "ref", start: 0, end: 5, every_frame: true, count: 24 });
    expect(images(whole)).toBe(5);
    expect(words(whole)).toContain("Frames 120–149 are left: look again with start 4.000");
    // A few to a sheet would be a picture a frame: more to each, and said.
    const few = await tool(app, "look_at_media", { media_id: "ref", start: 0, end: 1, every_frame: true, count: 1 });
    expect(images(few)).toBe(3);
    expect(words(few)).toContain("12 frames to a sheet, not 1");
    // One frame at a time, as the file has it.
    const full = await tool(app, "look_at_media", { media_id: "ref", times: [1, 2.5], detail: "full" });
    expect(images(full)).toBe(2);
    expect(words(full)).toContain("frame 75 (2.50 s), at full size");
    expect((await refused(app, "look_at_media", { media_id: "ref", times: [0, 1, 2, 3, 4, 4.1, 4.2, 4.3, 4.4], detail: "full" }))).toContain("at most 8 moments a look at full size");
  } finally {
    useNative(before);
  }
}, 120_000);

test("floorFrameTime maps any timestamp in frame k to frame k (never k+1)", async () => {
  const { floorFrameTime, desktopsSparse } = await import("../src/edit_tools.ts");
  // Frame 14 at 30 fps spans [14/30, 15/30) = [0.4667, 0.5000).
  // Middle/late in frame 14 (14.6/30 = 0.4867) must seek to (14 + 0.25)/30, NOT round to frame 15.
  expect(floorFrameTime(14.6 / 30, 30, 2)).toBeCloseTo(14.25 / 30, 8);
  expect(floorFrameTime(14.99 / 30, 30, 2)).toBeCloseTo(14.25 / 30, 8);
  expect(floorFrameTime(15.0 / 30, 30, 2)).toBeCloseTo(15.25 / 30, 8);
  // Clamps past duration to the last frame.
  expect(floorFrameTime(2.0, 30, 2)).toBeCloseTo(59.25 / 30, 8);
  // desktop_sparse fix does not mention V1's cover_cut_in.
  const sparseProject = newProject("p", "t", { width: 1920, height: 1080, fps: 30 });
  sparseProject.style = "bodycam";
  sparseProject.clips.push({ id: "c1", type: "text", track: sparseProject.tracks[0]!.id, start: 0, duration: 90, name: "Officer Desktop · Notepad" } as unknown as Project["clips"][number]);
  const sparse = desktopsSparse(sparseProject);
  expect(sparse.length).toBe(1);
  expect(String((sparse[0] as Record<string, unknown>).fix)).not.toContain("cover_cut_in");
});


// #78: get_edit_context, review_edit and the end-of-turn check each ran the whole audit again on the same revision,
// seconds apart, holding the server's thread for seconds each on an edit of thousands of clips.
test("the audit of a revision is run once while it holds, and again for a new revision, new words or a copy", async () => {
  const { app, id, fixture } = setUp("audit-kept");
  const clock = auditHooks.now;
  let now = 1_000_000;
  auditHooks.now = () => now;
  try {
    const path = fixture.dir + "/source.mp4";
    write(path, "");
    await byHand(app, id, (project) => {
      project.media.push(media({ id: "m", kind: "video", name: "source", path, duration: 1, has_audio: true }));
    });
    const transcript = app.media.paths(path).transcript;
    write(transcript, JSON.stringify({ model: "scribe", words: [{ text: "one", start: 0, end: 1 }] }));
    const runs = () => auditHooks.runs;
    const live = () => app.store.get(id)!;
    const start = runs();
    // Asked at once by two (the end check and a tool): one run.
    const [a, b] = await Promise.all([auditedGently(app, live().project, live().rev), auditedGently(app, live().project, live().rev)]);
    expect(runs() - start).toBe(1);
    expect(a).toEqual(b);
    expect(a).not.toBe(b);
    // Asked again a while later: the same.
    now += AUDIT_KEPT_MS - 1;
    await auditedGently(app, live().project, live().rev);
    expect(runs() - start).toBe(1);
    // Kept long enough: run again.
    now += 2;
    await auditedGently(app, live().project, live().rev);
    expect(runs() - start).toBe(2);
    // A new revision: run again.
    await byHand(app, id, (project) => {
      project.name = "renamed";
    });
    await auditedGently(app, live().project, live().rev);
    expect(runs() - start).toBe(3);
    // New words heard, same revision: run again.
    write(transcript + ".next", JSON.stringify({ model: "scribe", words: [{ text: "two", start: 0, end: 1 }] }));
    fs.renameSync(transcript + ".next", transcript);
    await auditedGently(app, live().project, live().rev);
    expect(runs() - start).toBe(4);
    await auditedGently(app, live().project, live().rev);
    expect(runs() - start).toBe(4);
    // A copy not saved (a plan's own check): each time.
    await auditedGently(app, live().project, null);
    await auditedGently(app, live().project, null);
    expect(runs() - start).toBe(6);
    expect(AUDIT_PENDING_MS).toBeLessThan(AUDIT_KEPT_MS);
  } finally {
    auditHooks.now = clock;
  }
});

test("a planned stage saves related changes together and returns the resulting audit and pictures", async () => {
  const { app, id, fixture } = setUp("stage");
  const drawn: number[][] = [];
  fixture.native.renderFrames = async ({ frames }) => {
    drawn.push(frames);
    return [{ data: Buffer.from("sheet"), width: 80, height: 60, mime: "image/png" }];
  };
  const operations = [0, 30].map((start) => ({ op: "add", clip: { type: "text", start, duration: 30, text: "Title" } }));
  const args = { base_rev: 1, operations, review_frames: [0, 29, 30, 59] };
  const result = await tool(app, "build_edit_stage", args);
  expect(result.isError, result.content[0]?.text).toBe(false);
  expect(drawn).toEqual([[0, 29, 30, 59]]);
  expect(app.store.get(id)!.rev).toBe(2);
  expect(result.content.some((item) => item.text?.includes("review_edit:") && item.text.includes("audit"))).toBe(true);
  expect(result.content.some((item) => item.type === "image")).toBe(true);
  expect(await refused(app, "build_edit_stage", args)).toContain("base_rev");
  expect(projectOf(app, id).clips).toHaveLength(2);
  const review = await tool(app, "build_edit_stage", { base_rev: 1, finish: true, review_frames: [0, 59] });
  expect(review.isError, review.content[0]?.text).toBe(false);
  expect(review.content[0]?.text).toContain("current revision 2");
  expect(review.content.some((item) => item.text?.includes("finish_edit:"))).toBe(true);
  expect(projectOf(app, id).clips).toHaveLength(2);
});

test("a stage rejects cross-project arguments and preserves the plan's all-or-nothing validation", async () => {
  const { app, id } = setUp("stage-guard");
  const args = { base_rev: 1, review_frames: [0], operations: [{ op: "add", clip: { type: "text", text: "Title", start: 0, duration: 30 } }] };
  expect(await refused(app, "build_edit_stage", { ...args, levels: { project_id: "elsewhere" } })).toContain("this project");
  expect(await refused(app, "build_edit_stage", { ...args, operations: [...args.operations, { op: "bad" }] })).toContain("unknown op");
  expect(projectOf(app, id).clips).toHaveLength(0);
  expect(await refused(app, "build_edit_stage", { ...args, review_frames: [60] })).toContain("visual review");
  expect(projectOf(app, id).clips).toHaveLength(1);
});

test("stage audit tables keep every warning, precise frame, suggested fix and pending check", () => {
  const issues = Array.from({ length: 50 }, (_, at) => ({ kind: "music_loud", at, clip: "c" + at, fix: "adjust level", db: at / 3 }));
  const report = JSON.stringify({ audit: { issues, picture_check_pending: ["a"] } });
  const compact = compactReport(report);
  expect(compact.length).toBeLessThan(report.length);
  const { audit } = JSON.parse(compact);
  expect(audit.picture_check_pending).toEqual(["a"]);
  expect(audit.issue_count).toBe(issues.length);
  const [{ common, columns, rows }] = audit.issue_tables;
  expect(rows.map((row: unknown[]) => ({ ...common, ...Object.fromEntries(row.map((v, i) => [columns[i], v])) }))).toEqual(issues);
});
