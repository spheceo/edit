// The agent's clips never take a name kept for the cleaned strips Edit lays ("Subtitles removed · …", "Watermark
// removed · …", and the stand-in "Burned-in cover · until removed"): Edit takes away what it didn't lay under them
// (Nov 25, Boyfriends: the agent's logo blurs went at once). Nor the old removal's "Text blur · …" (gone Dec 2): its
// frames still count as clean of their subtitles. Its own clips under those names (a cut's second half) stay the
// agent's to move, and Edit's saves are as before.

import { expect, test } from "bun:test";

import { reservedNameRefusal } from "../src/clean_strips.ts";
import type { Clip, Project } from "../src/model.ts";
import { fixtureHome } from "./helpers/home.ts";

const blur = (id: string, name: string, start = 0): Clip =>
  ({ id, track: "v2", type: "adjustment", name, start, duration: 30, fade_in: 0, fade_out: 0, opacity: 1, color: "blue", grade: { exposure: 0, contrast: 0, saturation: 0, temperature: 0, vignette: 0 }, blur: { radius: 28, x: 0, y: 0, width: 100, height: 60, feather: 8, shape: "rect" } }) as unknown as Clip;

const withClips = (project: Project, clips: Clip[]): Project => ({
  ...project,
  tracks: project.tracks.some((track) => track.id === "v2") ? project.tracks : ([...project.tracks, { id: "v2", kind: "video", hidden: false, muted: false, locked: false }] as Project["tracks"]),
  clips,
});

const STAND_IN = "Burned-in cover · until removed · c12";

test("a new clip under a name kept for the strips is refused; one already there under that name, or any other name, isn't", () => {
  const { store, cleanup } = fixtureHome("reserved-names");
  try {
    const strip = (id: string, name: string, start = 0) => ({ ...blur(id, name, start), type: "video" }) as unknown as Clip;
    const before = withClips(store.create("p", { width: 1920, height: 1080, fps: 30 }).project, [strip("c1", "Subtitles removed · c9")]);
    // Edit's own, moved or cut in two: the same name as one before.
    expect(reservedNameRefusal(before, withClips(before, [strip("c1", "Subtitles removed · c9", 10), strip("c2", "Subtitles removed · c9", 40)]))).toBeNull();
    // Anything named otherwise.
    expect(reservedNameRefusal(before, withClips(before, [...before.clips, blur("c3", "Logo blur · c12")]))).toBeNull();
    // The old removal's tracked blur: a new one is refused (its frames would count as clean of their subtitles), one
    // already in the project moves or is cut in two as before.
    expect(reservedNameRefusal(before, withClips(before, [...before.clips, blur("c3", "Text blur · c12")]))).toContain('"Text blur · c12" is a name Edit keeps');
    const tracked = withClips(before, [...before.clips, blur("c5", "Text blur · c9")]);
    expect(reservedNameRefusal(tracked, withClips(tracked, [...before.clips, blur("c5", "Text blur · c9", 10), blur("c6", "Text blur · c9", 40)]))).toBeNull();
    // A new one under the strips' names, or one renamed into them.
    for (const [name, type] of [["Subtitles removed · c12", "video"], ["Watermark removed · c12", "video"], [STAND_IN, "adjustment"]]) {
      const clip = { ...blur("c3", name!), type } as unknown as Clip;
      expect(reservedNameRefusal(before, withClips(before, [...before.clips, clip]))).toContain(`"${name}" is a name Edit keeps`);
    }
    expect(reservedNameRefusal(before, withClips(before, [strip("c1", "Watermark removed · c12")]))).toContain("Logo blur");
    // Only on the clips they're laid as: a text clip so named is the agent's own, never taken away.
    const callout = { ...blur("c4", "Watermark removed · demo"), type: "text", text: "demo" } as unknown as Clip;
    expect(reservedNameRefusal(before, withClips(before, [...before.clips, callout]))).toBeNull();
  } finally {
    cleanup();
  }
});

test("the store refuses the agent's save of such a clip, and only the agent's", async () => {
  const { store, cleanup } = fixtureHome("reserved-names-store");
  try {
    const live = store.create("p", { width: 1920, height: 1080, fps: 30 });
    const id = live.project.id;
    const added = withClips(live.project, [blur("c50", STAND_IN)]);
    // The agent's whole-project save (apply_edit_plan) and its read-modify-write (its tools).
    expect(await store.replace(id, live.rev, added, "agent").then(() => "saved", (error: unknown) => String(error))).toContain("is a name Edit keeps");
    expect(await store.update(id, "agent", (project) => Object.assign(project, withClips(project, [blur("c50", STAND_IN)]))).then(() => "saved", (error: unknown) => String(error))).toContain("is a name Edit keeps");
    expect(store.get(id)!.rev).toBe(live.rev);
    // The agent's undo or a kept version brought back (changes.ts) is the edit as it was: never refused.
    expect(await store.update(id, "agent", (project) => Object.assign(project, withClips(project, [blur("c50", STAND_IN)])), undefined, { restore: true }).then(() => "saved", (error: unknown) => String(error))).toBe("saved");
    // Any other save is Edit's own: never refused either.
    expect(await store.update(id, "test", (project) => Object.assign(project, withClips(project, [blur("c51", STAND_IN)]))).then(() => "saved", (error: unknown) => String(error))).toBe("saved");
  } finally {
    cleanup();
  }
});
