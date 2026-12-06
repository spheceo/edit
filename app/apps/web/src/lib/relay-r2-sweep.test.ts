// The relay's R2 sweep plan (relay/src/r2_sweep.ts): what each class would delete, and what no class ever touches.

import { describe, expect, it } from "vitest";

import { deletes, plan, projectRefs, SWEEP_ON, WAY_BACK_RETIRED, type Obj, type ProjectRefs, type SweepInput } from "../../../relay/src/r2_sweep";

const NOW = Date.UTC(2026, 11, 6);
const DAY = 86_400_000;
const old = (key: string, days = 40, size = 100): Obj => ({ key, size, at: NOW - days * DAY });

function input(objects: Obj[], extra: Partial<SweepInput> = {}): SweepInput {
  return { now: NOW, objects, projects: new Map(), others: new Set(), registry: [], reviewKeys: new Set(), stored: new Set(), ...extra };
}

const body = (media: { id: string; source: string; original: string; proxy: string }[], more: Record<string, unknown> = {}) =>
  JSON.stringify({ id: "p1", media: media.map((one) => ({ id: one.id, kind: "video", path: "x", cloud: { source: one.source, original: one.original, proxy: one.proxy } })), ...more });

const taken = (swept: ReturnType<typeof plan>) => swept.targets.map((target) => `${target.class} ${target.key}`).sort();

describe("the R2 sweep's plan", () => {
  it("takes footage no record names, a month old, with its sound copy; never what a project, a script or a recent registry row names, nor a key it can't place", () => {
    const projects = new Map<string, ProjectRefs | null>([["p1", projectRefs(body([{ id: "m1", source: "drive:usedFile123", original: "edit/originals/drive/usedFile123/a.mp4", proxy: "edit/proxies/drive/usedFile123.mp4" }]))]]);
    const swept = plan(input([
      old("edit/originals/drive/usedFile123/a.mp4"),
      old("edit/proxies/drive/usedFile123.mp4"),
      old("edit/originals/drive/goneFile123/b.mp4"),
      old("edit/sound/originals/drive/goneFile123/b.mp4.mov"),
      old("edit/pieces/v3/drive/goneFile123/audio/0.m4s"),
      old("edit/originals/drive/youngFile12/c.mp4", 10),
      old("edit/originals/youtube/scriptVid01/d.mp4"),
      old("edit/originals/sha256/aaaaaaaaaaaa/e.mp4"),
      old("edit/originals/drive/rowFile12345/f.mp4"),
      old("edit/proxies/jobs/x.json"),
      old("edit/originals/mystery"),
      old("edit/analysis/drive/goneFile123/transcript.json"),
    ], {
      projects,
      others: new Set(["youtube:scriptVid01"]),
      registry: [
        // A registry row names it by another source a project uses (a Drive file filed under its content's hash).
        { source: "drive:usedFile123", originalKey: "edit/originals/sha256/aaaaaaaaaaaa/e.mp4", proxyKey: null, updatedAt: NOW - 60 * DAY },
        { source: "drive:rowFile12345", originalKey: "edit/originals/drive/rowFile12345/f.mp4", proxyKey: null, updatedAt: NOW - 2 * DAY },
        { source: "drive:goneFile123", originalKey: "edit/originals/drive/goneFile123/b.mp4", proxyKey: null, updatedAt: NOW - 60 * DAY },
      ],
    }));
    expect(taken(swept)).toEqual(["footage edit/originals/drive/goneFile123/b.mp4", "footage edit/pieces/v3/drive/goneFile123/audio/0.m4s", "footage edit/sound/originals/drive/goneFile123/b.mp4.mov"]);
    expect(swept.registry).toEqual([{ key: "edit/originals/drive/goneFile123/b.mp4", field: "originalReady" }]);
    expect(swept.classes.footage).toMatchObject({ objects: 3, bytes: 300, deletes: false });
  });

  it("a cleared project no longer names what the footage sweep cleared, so what it left goes; its own renders stay", () => {
    const text = body([
      { id: "m1", source: "drive:clearedF12", original: "edit/originals/drive/clearedF12/a.mp4", proxy: "edit/proxies/drive/clearedF12.mp4" },
      { id: "m2", source: "sha256:bbbbbbbbbbbb", original: "edit/originals/sha256/bbbbbbbbbbbb/render.mp4", proxy: "edit/originals/sha256/bbbbbbbbbbbb/render.mp4" },
    ]);
    const cleared = { at: NOW - 40 * DAY, media: [{ key: "edit/originals/drive/clearedF12/a.mp4", source: { kind: "drive", id: "drive:clearedF12" } }], targets: ["edit/originals/drive/clearedF12/a.mp4"] };
    const swept = plan(input([old("edit/sound/originals/drive/clearedF12/a.mp4.mov"), old("edit/originals/sha256/bbbbbbbbbbbb/render.mp4")], { projects: new Map([["p1", projectRefs(text, JSON.stringify(cleared))]]) }));
    expect(taken(swept)).toEqual(["footage edit/sound/originals/drive/clearedF12/a.mp4.mov"]);
  });

  it("a body it couldn't read holds every footage, effect and export back", () => {
    const swept = plan(input([old("edit/originals/drive/goneFile123/b.mp4"), old("edit/exports/p1/effect-x-0123456789ab.mp4")], { projects: new Map([["p1", null]]) }));
    expect(swept.targets).toEqual([]);
    expect(swept.held[0]).toContain("couldn't be read");
  });

  it("takes a cleaned copy no record names a week after it was written", () => {
    const swept = plan(input([old("edit/originals/sha256/cccccccccccc/Cop (cleaned 1a2b3c).mp4", 8), old("edit/originals/sha256/dddddddddddd/Cop (cleaned 4d5e6f).mp4", 3)]));
    expect(taken(swept)).toEqual(["cleaned edit/originals/sha256/cccccccccccc/Cop (cleaned 1a2b3c).mp4"]);
  });

  it("keeps an effect's named render and the newest other (the undo); a deleted project's renders all go", () => {
    const text = JSON.stringify({ media: [{ id: "e", kind: "video", path: "http://127.0.0.1:7700/api/cloud/preview?key=edit%2Fexports%2Fp1%2Feffect-map-aaaaaaaaaaaa.mp4" }] });
    const swept = plan(input([
      old("edit/exports/p1/effect-map-aaaaaaaaaaaa.mp4", 20),
      old("edit/exports/p1/effect-map-bbbbbbbbbbbb.mp4", 15),
      old("edit/exports/p1/effect-map-cccccccccccc.mp4", 30),
      old("edit/exports/p1/effect-map-dddddddddddd.mp4", 3),
      old("edit/exports/p2/effect-map-eeeeeeeeeeee.mp4", 9),
    ], { projects: new Map([["p1", projectRefs(text)]]) }));
    // d is the newest unnamed (kept as the undo); b and c go; p2 is deleted.
    expect(taken(swept)).toEqual(["effects edit/exports/p1/effect-map-bbbbbbbbbbbb.mp4", "effects edit/exports/p1/effect-map-cccccccccccc.mp4", "effects edit/exports/p2/effect-map-eeeeeeeeeeee.mp4"]);
  });

  it("keeps every file of a folder a live review version names, any version; takes an unnamed folder's a week on", () => {
    const swept = plan(input([
      old("edit/reviews/p1/aaaa/video.mp4", 40),
      old("edit/reviews/p1/aaaa/transcript.json", 40),
      old("edit/reviews/p1/bbbb/video.mp4", 40),
      old("edit/reviews/p1/cccc/video.mp4", 2),
      old("edit/reviews/tmp/x.mp4", 3),
    ], { reviewKeys: new Set(["edit/reviews/p1/aaaa/video.mp4"]) }));
    expect(taken(swept)).toEqual(["reviews edit/reviews/p1/bbbb/video.mp4", "reviews edit/reviews/tmp/x.mp4"]);
  });

  it("keeps a project's newest export archive; the rest go once it's a week old; a deleted project's after a month", () => {
    const projects = new Map<string, ProjectRefs | null>([["p1", projectRefs("{}")], ["p3", projectRefs("{}")], ["p4", projectRefs(JSON.stringify({ drive: { key: "edit/exports/p4/named.mp4" } }))]]);
    const swept = plan(input([
      old("edit/exports/p1/v1.mp4", 30),
      old("edit/exports/p1/v2.mp4", 8),
      old("edit/exports/p3/v1.mp4", 30),
      old("edit/exports/p3/v2.mp4", 2),
      old("edit/exports/p4/named.mp4", 30),
      old("edit/exports/p4/v2.mp4", 10),
      old("edit/exports/p2/v1.mp4", 31),
      old("edit/exports/p2/v2.mp4", 20),
      old("edit/exports/p1/fonts/a/a.ttf", 30),
      old("edit/exports/playback/p1/x.mp4", 30),
    ], { projects }));
    expect(taken(swept)).toEqual(["exports edit/exports/p1/v1.mp4", "exports edit/exports/p2/v1.mp4"]);
  });

  it("plans replaced bodies, but never deletes one before the way back is retired on Dec 20", () => {
    const swept = plan(input([old("edit/projects/uploads/kgkept", 5), old("edit/projects/uploads/kgreplaced", 5)], { stored: new Set(["edit/projects/uploads/kgkept"]) }));
    expect(taken(swept)).toEqual(["bodies edit/projects/uploads/kgreplaced"]);
    SWEEP_ON.bodies = true;
    try {
      expect(deletes("bodies", NOW)).toBe(false);
      expect(deletes("bodies", WAY_BACK_RETIRED)).toBe(true);
    } finally {
      SWEEP_ON.bodies = false;
    }
  });

  it("never looks outside edit/, nor at the analysis", () => {
    expect(plan(input([old("repack/x.mp4"), old("projects/y.json"), old("edit/analysis/drive/x/transcript.json")])).targets).toEqual([]);
  });
});
