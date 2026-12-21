// The relay's R2 sweep plan (relay/src/r2_sweep.ts): what each class would delete, and what no class ever touches.

import { describe, expect, it } from "vitest";

import { deletes, doneFor, freshMs, gather, plan, projectRefs, SWEEP_ON, WAY_BACK_RETIRED, type LiveVersion, type Obj, type ProjectRefs, type SweepInput } from "../../../relay/src/r2_sweep";
import { SCRIPT_APP, SCRIPT_KEYS } from "../../../relay/src/script_names";

const NOW = Date.UTC(2026, 11, 6);
const DAY = 86_400_000;
const old = (key: string, days = 40, size = 100): Obj => ({ key, size, at: NOW - days * DAY });

function input(objects: Obj[], extra: Partial<SweepInput> = {}): SweepInput {
  return { now: NOW, objects, projects: new Map(), others: new Set(), registry: [], versions: [], settled: new Set(), stored: new Set(), ...extra };
}

const body = (media: { id: string; source: string; original: string; proxy: string }[], more: Record<string, unknown> = {}) =>
  JSON.stringify({ id: "p1", media: media.map((one) => ({ id: one.id, kind: "video", path: "x", cloud: { source: one.source, original: one.original, proxy: one.proxy } })), ...more });

/** A live Edit review version of project `sourceId` naming `keys`. */
const version = (sourceId: string, n: number, keys: string[], app = "edit"): LiveVersion => ({ id: `${sourceId}-v${n}`, reviewId: `r-${sourceId}`, n, app, sourceId, keys });

const taken = (swept: ReturnType<typeof plan>) => swept.targets.map((target) => `${target.class} ${target.key}`).sort();

describe("temporary files and archived shared copies", () => {
  it("keeps raw and escaped references spanning scan boundaries in a large timeline", () => {
    const key = "edit/exports/p1/effect-card-123456789abc.mp4";
    const across = (reference: string) => " ".repeat(64 * 1024 - 32) + reference;
    const text = JSON.stringify({
      media: [],
      a: across("edit%2Foriginals%2Fdrive%2FdriveFileAcrossABoundary%2Fclip.mp4"),
      b: across(encodeURIComponent(key)),
      c: across("youtube:aBcDeFgHiJk"),
      d: key,
    });
    const refs = projectRefs(text);
    expect(refs.ids).toEqual(new Set(["drive:driveFileAcrossABoundary", "youtube:aBcDeFgHiJk"]));
    expect(refs.exports).toEqual(new Set([key]));
  });

  const source = "drive:folderFile123456";
  const original = "edit/originals/drive/folderFile123456/scene.mp4";
  const proxy = "edit/proxies/drive/folderFile123456.mp4";
  const sound = "edit/sound/originals/drive/folderFile123456/scene.mp4.mov";
  const playback = "edit/exports/playback/p1/0123456789abcdef.mp4";
  const refs = projectRefs(JSON.stringify({ media: [{ kind: "video", cloud: { source, original, proxy, size: 100 } }] }));
  const registry = [{ id: "mid", source, originalKey: original, originalReady: true, proxyKey: proxy, proxyReady: true, size: 100, updatedAt: NOW - 40 * DAY }];
  const projects = new Map([["p1", refs], ["p2", refs]]);
  const idle = new Set(["p1", "p2"]);

  it("only takes five-day intermediates when every owner is idle and their source is intact", () => {
    const objects = [old(original), old(proxy, 5), old(sound, 5), old(playback, 5), old("edit/exports/playback/p1/other.mp4")];
    const ready = { registry, projects, idle };
    const swept = plan(input(objects, ready));
    expect(taken(swept)).toEqual([playback, proxy, sound].map((key) => "intermediates " + key));
    expect(swept.registry).toEqual([{ key: proxy, field: "proxyReady", ids: ["mid"] }]);
    expect(freshMs("edit-sweep:intermediates")).toBe(5 * DAY);
    expect(taken(plan({ ...input(objects, ready), now: NOW - 1 }))).toEqual([]);
    expect(taken(plan(input(objects, { ...ready, idle: new Set(["p2"]) })))).toEqual([]);
    for (const extra of [
      { others: new Set([source]) },
      { registry: [{ ...registry[0]!, originalReady: false }] },
      { registry: [{ ...registry[0]!, updatedAt: NOW - DAY }] },
      { registry: [{ ...registry[0]!, size: 99 }] },
      { projects: new Map([...projects, ["unread", null] as const]) },
    ]) expect(taken(plan(input(objects.slice(0, 3), { ...ready, ...extra })))).toEqual([]);
    expect(taken(plan(input([old(proxy), old(sound)], ready)))).toEqual([]);
    // A missing registry proxy flag must not affect the full recording.
    expect(taken(plan(input(objects.slice(0, 3), { ...ready, registry: [{ ...registry[0]!, proxyReady: false }] })))).toEqual(["intermediates " + sound]);
  });

  it("releases only an exact Drive file of an archived script after 30 days, with every reference accounted for", async () => {
    const saved = NOW - 30 * DAY;
    const row = { scriptId: "a1", summary: { sourceKind: "drive", status: "ready", durationMs: 3000 }, updatedAt: saved,
      files: [{ name: "edit-shared.json", key: "shared" }, { name: "drive/manifest.json", key: "manifest" }], archived: { at: saved } };
    const shared = JSON.stringify([{ source, key: original }]);
    const scan = async (other: Record<string, unknown> = {}, available = true, body: string | null = null) => {
      const gathered = await gather({
        objects: async () => [old(original, 30), old(proxy), old(sound)],
        rows: async (sql) => {
          if (sql.includes('FROM "writerScripts"')) return [row, { ...row, scriptId: "a2", ...other }];
          if (sql.includes('FROM "editProjects"') && body !== null) return [{ projectId: "p1", bodyKey: "body", updatedAt: saved }];
          if (sql.includes('FROM "editMedia"')) return [{ ...registry[0], _id: "mid", originalReady: 1, proxyReady: 0, proxyKey: null }];
          return [];
        },
        text: async (key) => key === "body" ? body : key === "shared" ? shared : JSON.stringify({ recordings: [{ id: "folderFile123456", size: 100 }] }),
        canRestore: async (id, size, at) => available && id === source && size === 100 && at === saved,
      }, NOW);
      return plan(gathered);
    };
    const yes = await scan();
    expect(taken(yes)).toEqual(["footage " + original]);
    expect(yes.registry).toEqual([{ key: original, field: "originalReady", ids: ["mid"] }]);
    for (const over of [{ archived: null }, { restore: {} }, { lockedUntil: NOW + 1 }, { openNotes: 1 }, { activityAt: saved + 1 }, { files: [{ name: "edit-shared.json", key: "shared" }] }]) {
      expect(taken(await scan(over))).toEqual([]);
    }
    expect(taken(await scan({}, false))).toEqual([]);
    expect(taken(await scan({}, true, JSON.stringify({ media: [{ cloud: { original, source } }] })))).toEqual([]);
    expect(taken(await scan({}, true, "{broken"))).toEqual([]);
  });
});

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
    expect(swept.registry).toEqual([{ key: "edit/originals/drive/goneFile123/b.mp4", field: "originalReady", ids: [] }]);
    expect(swept.classes.footage).toMatchObject({ objects: 3, bytes: 300, deletes: true });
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
    ], { projects: new Map([["p1", projectRefs(text)]]), idle: new Set(["p1"]) }));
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
    ], { versions: [version("p1", 1, ["edit/reviews/p1/aaaa/video.mp4"]), version("p1", 2, ["edit/reviews/p1/dddd/video.mp4"])] }));
    expect(taken(swept)).toEqual(["reviews edit/reviews/p1/bbbb/video.mp4", "reviews edit/reviews/tmp/x.mp4"]);
    expect(swept.retire).toEqual([]);
  });

  it("a settled project keeps its review's newest version; the older ones retire with their folders' files, but never what a staying version names", () => {
    const versions = [
      version("p1", 1, ["edit/reviews/p1/v1/video.mp4", "edit/reviews/p1/v1/poster.jpg", "edit/reviews/p1/shared/transcript.json"]),
      version("p1", 2, ["edit/reviews/p1/v2/video.mp4", "edit/reviews/p1/v2/poster.jpg"]),
      version("p1", 3, ["edit/reviews/p1/v3/video.mp4", "edit/reviews/p1/shared/transcript.json"]),
      // A live project's older version, and a done script's review: both stay.
      version("p2", 1, ["edit/reviews/p2/v1/video.mp4"]),
      version("p2", 2, ["edit/reviews/p2/v2/video.mp4"]),
      version("s1", 1, [`${SCRIPT_KEYS}reviews/s1/v1/script.json`], SCRIPT_APP),
      version("s1", 2, [`${SCRIPT_KEYS}reviews/s1/v2/script.json`], SCRIPT_APP),
    ];
    const swept = plan(input([
      old("edit/reviews/p1/v1/video.mp4", 60, 1000),
      old("edit/reviews/p1/v1/poster.jpg", 60),
      old("edit/reviews/p1/v1/full.mp4", 60, 3000),
      old("edit/reviews/p1/v2/video.mp4", 50, 1000),
      old("edit/reviews/p1/v3/video.mp4", 40, 1000),
      old("edit/reviews/p1/shared/transcript.json", 60),
      old("edit/reviews/p2/v1/video.mp4", 60),
      old("edit/reviews/p2/v2/video.mp4", 40),
    ], { versions, settled: new Set(["p1", "s1"]) }));
    expect(taken(swept)).toEqual([
      "versions edit/reviews/p1/v1/full.mp4",
      "versions edit/reviews/p1/v1/poster.jpg",
      "versions edit/reviews/p1/v1/video.mp4",
      "versions edit/reviews/p1/v2/video.mp4",
    ]);
    expect(swept.retire).toEqual([
      { id: "p1-v1", reviewId: "r-p1", projectId: "p1", n: 1, keys: ["edit/reviews/p1/v1/video.mp4", "edit/reviews/p1/v1/poster.jpg", "edit/reviews/p1/v1/full.mp4"] },
      // Its poster is gone already: the row still retires.
      { id: "p1-v2", reviewId: "r-p1", projectId: "p1", n: 2, keys: ["edit/reviews/p1/v2/video.mp4"] },
    ]);
    expect(swept.classes.versions).toMatchObject({ objects: 4, bytes: 5100, deletes: true });
  });

  it("an approved review (one live version) has nothing to retire", () => {
    const swept = plan(input([old("edit/reviews/p1/v2/video.mp4")], { versions: [version("p1", 2, ["edit/reviews/p1/v2/video.mp4"])], settled: new Set(["p1"]) }));
    expect(swept.targets).toEqual([]);
    expect(swept.retire).toEqual([]);
  });

  it("done for a week: Done, then no commit, open or Done for 7 days; never Done but untouched 15 days counts too; nobody holding it", () => {
    const at = (days: number) => NOW - days * DAY;
    expect(doneFor(7, { updatedAt: at(40), openedAt: at(9), doneAt: at(8), lockedUntil: null }, NOW)).toBe(true);
    expect(doneFor(7, { updatedAt: at(40), openedAt: at(3), doneAt: at(8), lockedUntil: null }, NOW)).toBe(false);
    expect(doneFor(7, { updatedAt: at(40), openedAt: null, doneAt: null, lockedUntil: null }, NOW)).toBe(true);
    expect(doneFor(7, { updatedAt: at(40), openedAt: at(10), doneAt: null, lockedUntil: null }, NOW)).toBe(false);
    expect(doneFor(7, { updatedAt: at(40), openedAt: null, doneAt: at(8), lockedUntil: NOW + 60_000 }, NOW)).toBe(false);
  });

  it("a done project's staying version lets its full-quality file go and its fullKey become null; a live project's, a young file and one another version names stay", () => {
    const meta = (fullKey: string) => JSON.stringify({ fullKey, fullUpload: null, export: { width: 1920.0 } });
    const versions: LiveVersion[] = [
      { ...version("p1", 2, ["edit/reviews/p1/v2/video.mp4", "edit/reviews/p1/v2/full.mov"]), fullKey: "edit/reviews/p1/v2/full.mov", meta: meta("edit/reviews/p1/v2/full.mov") },
      { ...version("p2", 1, ["edit/reviews/p2/v1/video.mp4", "edit/reviews/p2/v1/full.mp4"]), fullKey: "edit/reviews/p2/v1/full.mp4", meta: meta("edit/reviews/p2/v1/full.mp4") },
      { ...version("p3", 1, ["edit/reviews/p3/v1/video.mp4", "edit/reviews/p3/v1/full.mp4"]), fullKey: "edit/reviews/p3/v1/full.mp4", meta: meta("edit/reviews/p3/v1/full.mp4") },
      { ...version("p4", 1, ["edit/reviews/p4/v1/full.mp4"]), fullKey: "edit/reviews/p4/v1/full.mp4", meta: meta("edit/reviews/p4/v1/full.mp4") },
      { ...version("p5", 1, ["edit/reviews/p4/v1/full.mp4"]), id: "p5-other" },
    ];
    const swept = plan(input([
      old("edit/reviews/p1/v2/video.mp4", 20),
      old("edit/reviews/p1/v2/full.mov", 20, 4000),
      old("edit/reviews/p2/v1/full.mp4", 20),
      old("edit/reviews/p3/v1/full.mp4", 3),
      old("edit/reviews/p4/v1/full.mp4", 20),
    ], { versions, settled: new Set(["p1", "p3", "p4"]) }));
    expect(taken(swept)).toEqual(["full edit/reviews/p1/v2/full.mov"]);
    expect(swept.unfull).toEqual([{ id: "p1-v2", reviewId: "r-p1", projectId: "p1", key: "edit/reviews/p1/v2/full.mov", meta: meta("edit/reviews/p1/v2/full.mov"), next: '{"fullKey":null,"fullUpload":null,"export":{"width":1920.0}}' }]);
    expect(swept.classes.full).toMatchObject({ objects: 1, bytes: 4000, deletes: true });
  });

  it("keeps a project's newest export archive; the rest go once it's a week old; a deleted project's after 15 days", () => {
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
    expect(taken(swept)).toEqual(["exports edit/exports/p1/v1.mp4", "exports edit/exports/p2/v1.mp4", "exports edit/exports/p2/v2.mp4"]);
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
