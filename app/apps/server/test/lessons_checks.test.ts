// A channel's machine-checkable lessons held by Edit (Dec 5, #67 and #103):
// the zoom checks read their closeness from the channel, the Windows screens
// their count, the transitions their kinds (refused when placed, named when
// in a graphic, never asked to be varied), and the first pass can't leave a
// vignette snapping or a cut-in's look without its fades.

import { afterAll, beforeAll, describe, expect, test } from "bun:test";

import * as addons from "../src/addons.ts";
import * as agentLibrary from "../src/agent_library.ts";
import * as cutin from "../src/cutin.ts";
import { apply, audit, hooks } from "../src/edit_plan.ts";
import { windowsUnderused } from "../src/edit_tools.ts";
import { interrogationIssues } from "../src/framing.ts";
import type { Clip, Project, VideoClip } from "../src/model.ts";
import { offLesson } from "../src/transitions.ts";
import { snaps } from "../src/vignettes.ts";
import { clip, media, project as newProject, stubNative } from "./helpers/model.ts";

function on(channel: string, name: addons.Name, settings: Record<string, unknown> = {}): agentLibrary.Skill {
  return { name: addons.skillOf(name), text: addons.write(name, true, settings), key: agentLibrary.ownKey("skill", agentLibrary.laneKey(channel, "edit"), addons.skillOf(name)), latest: 1 };
}

const saved = { ...hooks };
beforeAll(() => {
  stubNative();
  hooks.oneColourPerPerson = () => [];
  hooks.textOnFaces = () => [];
  hooks.picturesOnFaces = () => [];
  agentLibrary.useSkillsForTests([
    on("ch-fill", "interrogation-structure", { punch_in: 1 }),
    on("ch-subtle", "interrogation-structure", { punch_in: 1.12, room_share: 0.5 }),
    on("ch-desk", "windows-screens", { least: 1 }),
    on("ch-leaks", "transitions", { kinds: ["light_leak"] }),
  ]);
});
afterAll(() => {
  Object.assign(hooks, saved);
  agentLibrary.useSkillsForTests([]);
});

/** A 720×480 tape at fill on v1 through a 300-frame intro, and a bridge's room on v2 after it. */
function tape(channel: string | null): Project {
  const p = newProject("lessons");
  p.style = "interrogation";
  if (channel !== null) p.channel = channel;
  p.media.push(media({ id: "room", name: "room.mp4", path: "/room.mp4", kind: "video", duration: 600, width: 720, height: 480 }));
  p.clips.push(clip({ id: "teaser", type: "video", media: "room", track: "v1", start: 0, duration: 300, source_in: 0 }));
  apply(p, [{ op: "fill_frame" }]);
  p.clips.push(clip({ id: "r1", name: "Cut-in 1 · B-roll: the room", track: "v2", start: 300, duration: 400, type: "video", media: "room", source_in: 20, speed: 1, transform: { x: 0, y: 0, scale: 1.19, rotation: 0 } }));
  return p;
}

const PARTS = [{ start: 0, end: 300, kind: "intro" }, { start: 300, end: 700, kind: "broll" }];
const kinds = (p: Project) => (interrogationIssues(p, PARTS, () => []) as { kind: string; fix?: string }[]).filter((one) => one.kind === "teaser_wide" || one.kind === "room_wide");

describe("the zoom checks read the channel's closeness (#67)", () => {
  test("Edit's default asks for a subtle punch-in; a channel resting at fill (punch_in 1) is asked for none", () => {
    expect(kinds(tape(null)).map((one) => one.kind).sort()).toEqual(["room_wide", "teaser_wide"]);
    expect(addons.has(tape("ch-fill"), "interrogation-structure")).toBe(true);
    expect(kinds(tape("ch-fill"))).toEqual([]);
  });

  test("a channel's own closeness is what's asked for, and named in the fix", () => {
    const p = tape("ch-subtle");
    const found = kinds(p);
    expect(found.map((one) => one.kind).sort()).toEqual(["room_wide", "teaser_wide"]);
    expect(found.find((one) => one.kind === "teaser_wide")!.fix).toContain("1.12–1.15×");
    expect(found.find((one) => one.kind === "room_wide")!.fix).toContain("at least 50%");
    // 1.1× the filled frame is enough for Edit's 1.08, not for this channel's 1.12.
    const teaser = p.clips.find((one) => one.id === "teaser") as VideoClip;
    const filled = teaser.transform.scale;
    teaser.keyframes = { scale: [{ frame: 0, value: filled, ease: "linear" }, { frame: 299, value: filled * 1.1, ease: "linear" }] };
    expect(kinds(p).some((one) => one.kind === "teaser_wide")).toBe(true);
    teaser.keyframes = { scale: [{ frame: 0, value: filled, ease: "linear" }, { frame: 299, value: filled * 1.13, ease: "linear" }] };
    expect(kinds(p).some((one) => one.kind === "teaser_wide")).toBe(false);
  });

  test("a channel can't set a closeness past the subtle range or outside 1 to 1.5", () => {
    expect("error" in addons.checked("interrogation-structure", { punch_in: 2 })).toBe(true);
    expect("error" in addons.checked("interrogation-structure", { room_share: 1.5 })).toBe(true);
    expect(addons.checked("interrogation-structure", { punch_in: 1, room_share: 0 })).toEqual({ settings: { punch_in: 1, room_share: 0 } });
  });
});

describe("Windows screens: the channel's least (#103: czs45 had none)", () => {
  function narrated(channel: string): Project {
    const p = newProject("desk");
    p.channel = channel;
    p.script = { blocks: [1, 2, 3].map((n) => ({ kind: "narration", text: `cut-in ${n}` })) } as unknown as Project["script"];
    return p;
  }

  test("three cut-ins ask for no screen by one in six, but the channel's least asks for one; the agent's own desktop effect meets it", () => {
    expect(windowsUnderused(narrated("ch-desk"))).toMatchObject([{ kind: "windows_underused", screens: 0, at_least: 1 }]);
    const p = narrated("ch-desk");
    p.media.push(media({ id: "d", name: "desktop-case1", path: "/d.mp4", kind: "video", duration: 10, width: 1920, height: 1080, effect: "desktop-case1", effect_key: "k" }));
    p.clips.push(clip({ id: "desk", type: "video", media: "d", track: "v2", start: 0, duration: 120, source_in: 0 }));
    expect(windowsUnderused(p)).toEqual([]);
  });

  test("least and every are whole numbers in range", () => {
    expect("error" in addons.checked("windows-screens", { least: 1.5 })).toBe(true);
    expect("error" in addons.checked("windows-screens", { every: 0 })).toBe(true);
    expect(addons.checked("windows-screens", { least: 2, every: 4 })).toEqual({ settings: { least: 2, every: 4 } });
  });
});

describe("the channel's transitions (#103: glitch joins, flashes and shutters against a light-leak lesson)", () => {
  function cut(channel: string | null): Project {
    const p = newProject("joins");
    if (channel !== null) p.channel = channel;
    p.media.push(media({ id: "f", name: "f.mp4", path: "/f.mp4", kind: "video", duration: 600, width: 1920, height: 1080 }));
    p.clips.push(clip({ id: "footage", type: "video", media: "f", track: "v1", start: 0, duration: 3000, source_in: 0 }));
    return p;
  }

  test("set, another kind is refused where it's placed; the channel's own is placed; unset, any goes", () => {
    const p = cut("ch-leaks");
    expect(() => apply(p, [{ op: "transition", kind: "flash", at: 300 }])).toThrow("this channel's transitions are light_leak");
    apply(p, [{ op: "transition", kind: "light_leak", at: 300 }]);
    expect(p.clips.some((one) => one.name === "Light leak")).toBe(true);
    // The video's opening dip isn't a cut-in's transition.
    apply(p, [{ op: "transition", kind: "open" }]);
    const free = cut(null);
    apply(free, [{ op: "transition", kind: "flash", at: 300 }]);
    expect(free.clips.some((one) => one.name === "Flash")).toBe(true);
  });

  test("the audit names a flash placed by name, a shutter graphic by its name and a glitch coded into the agent's graphic; the channel's leak passes", () => {
    const p = cut("ch-leaks");
    p.clips.push(clip({ id: "fl", type: "solid", name: "Flash", track: "v3", start: 600, duration: 6, fill: [1, 1, 1, 1] }));
    const effect = (id: string, name: string, at: number) => {
      p.media.push(media({ id: `m-${id}`, name, path: `/${name}.mp4`, kind: "video", duration: 10, width: 1920, height: 1080, effect: name, effect_key: "k" }));
      p.clips.push(clip({ id, type: "video", media: `m-${id}`, track: "v2", start: at, duration: 90, source_in: 0 }));
    };
    effect("keys", "cutin-keys", 900);
    effect("shut", "shutter-in", 1200);
    effect("leak", "light-leak", 1500);
    const code: Record<string, string> = { "cutin-keys": "function join(t) { return glitchSlices(t); }", "shutter-in": "", "light-leak": "const leak = 1;" };
    const found = offLesson(p, (name) => code[name] ?? null) as { transition: string; clips: string[] }[];
    expect(found.map((one) => [one.transition, one.clips])).toEqual([
      ["flash", ["fl"]],
      ["glitch", ["keys"]],
      ["shutter", ["shut"]],
    ]);
    // Unset: nothing said, whatever's there.
    const free = cut(null);
    free.clips.push(clip({ id: "fl", type: "solid", name: "Flash", track: "v3", start: 600, duration: 6, fill: [1, 1, 1, 1] }));
    expect(offLesson(free, () => null)).toEqual([]);
  });

  test("the same leak on every cut-in is the lesson, never repetitive_transitions", () => {
    const leaks = (channel: string | null) => {
      const p = cut(channel);
      apply(p, [300, 600, 900, 1200, 1500].map((at) => ({ op: "transition", kind: "light_leak", at })));
      return (audit(p).issues as { kind: string }[]).filter((one) => one.kind === "repetitive_transitions").length;
    };
    expect(leaks("ch-leaks")).toBe(0);
    // Unset, five flashes alike still read as a template.
    const p = cut(null);
    apply(p, [300, 600, 900, 1200, 1500].map((at) => ({ op: "transition", kind: "flash", at })));
    expect((audit(p).issues as { kind: string }[]).some((one) => one.kind === "repetitive_transitions")).toBe(true);
  });

  test("kinds are a list of known transitions (empty: any)", () => {
    expect(addons.checked("transitions", { kinds: [] })).toEqual({ settings: { kinds: [] } });
    expect("error" in addons.checked("transitions", { kinds: ["sparkle"] })).toBe(true);
    expect(addons.checked("transitions", { kinds: ["light_leak", "dissolve"] })).toEqual({ settings: { kinds: ["light_leak", "dissolve"] } });
  });
});

describe("vignettes fade by default (#103: 82 snapping in two first edits)", () => {
  test("a vignette a plan lays mid-video fades in and out by itself; one it doesn't touch is left for the audit", () => {
    const p = newProject("vig");
    p.media.push(media({ id: "f", name: "f.mp4", path: "/f.mp4", kind: "video", duration: 600, width: 1920, height: 1080 }));
    p.clips.push(clip({ id: "footage", type: "video", media: "f", track: "v1", start: 0, duration: 3000, source_in: 0 }));
    p.clips.push(clip({ id: "old", type: "adjustment", track: "v3", start: 2000, duration: 200, grade: { exposure: 0, contrast: 0, saturation: 0, temperature: 0, vignette: 0.6 } }));
    apply(p, [{ op: "add", clip: { type: "adjustment", track: "new", name: "Teaser look", start: 300, duration: 200, grade: { exposure: 0, contrast: 0, saturation: 0, temperature: 0, vignette: 0.6 } } }]);
    const look = p.clips.find((one) => one.name === "Teaser look")!;
    expect([look.fade_in, look.fade_out]).toEqual([12, 12]);
    expect(snaps(p).map((edge) => edge.clip)).toEqual(["old", "old"]);
  });

  test("a cut-in's B-roll look fades at the cut-in's own start and end", () => {
    const p = newProject("look");
    p.media.push(media({ id: "m1", name: "b.mp4", path: "/b.mp4", kind: "video", duration: 600, width: 1920, height: 1080 }));
    p.clips.push(clip({ id: "before", type: "video", media: "m1", track: "v1", start: 0, duration: 300, source_in: 0 }));
    p.clips.push(clip({ id: "card", track: "v1", start: 300, duration: 300, type: "solid", fill: [0, 0, 0, 1] }));
    p.clips.push(clip({ id: "after", type: "video", media: "m1", track: "v1", start: 600, duration: 300, source_in: 300 }));
    p.script = { blocks: [{ kind: "narration", text: "The building.", clip: "card" }] } as unknown as Project["script"];
    cutin.cover(p, { cut_in: 1, shots: [{ media: "m1", source_in: 10 }] });
    const look = p.clips.find((one: Clip) => one.name === "Cut-in 1 · B-roll look")!;
    expect(look.fade_in).toBeGreaterThan(1);
    expect(look.fade_out).toBeGreaterThan(1);
    expect(snaps(p)).toEqual([]);
  });
});
