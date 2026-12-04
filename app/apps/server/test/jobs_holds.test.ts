// What a module holds for a job's row only while it's live (jobs.ts `whileLive`; #73: a waiting share's graphics kept
// waited on) is let go of however the row ends, in the job layer, so no path leaves it held until Edit restarts.

import { expect, test } from "bun:test";
import * as fs from "node:fs";
import * as nodePath from "node:path";

import * as effects from "../src/effects.ts";
import * as jobs from "../src/jobs.ts";
import { fixtureHome } from "./helpers/home.ts";

/** A share's row, waiting for its graphics, with a hold on it: what the hold has let go of so far. */
function heldShare(home: string, project: string) {
  const key = jobs.begin(home, "share", project, { export: {} });
  jobs.wait(home, key, "The court-e effect is still rendering (5700 of 6045 frames): export again in a minute or two.");
  const released: number[] = [];
  jobs.whileLive(home, key, "graphics waited on", () => released.push(1));
  return { key, released };
}

const endings: [string, (home: string, key: string, project: string) => void][] = [
  ["done", (home, key) => jobs.settle(home, key, "done")],
  ["failed", (home, key) => jobs.settle(home, key, "failed", { error: "Edit's to fix" })],
  ["cancelled (crossed off)", (home, key) => jobs.end(home, key)],
  [
    "removed from the table by another write",
    (home, key) => {
      const path = nodePath.join(home, "jobs.json");
      const rows = JSON.parse(fs.readFileSync(path, "utf8")) as { key: string }[];
      fs.writeFileSync(path, JSON.stringify(rows.filter((row) => row.key !== key)));
      // The next write of the table, by anything, finds it gone.
      jobs.begin(home, "export", "elsewhere", {});
    },
  ],
  [
    "superseded by another run under its key",
    (home, key) => {
      const path = nodePath.join(home, "jobs.json");
      const rows = JSON.parse(fs.readFileSync(path, "utf8")) as { key: string; started_ms: number; state: string }[];
      for (const row of rows) if (row.key === key) Object.assign(row, { started_ms: row.started_ms - 60_000, state: "running" });
      fs.writeFileSync(path, JSON.stringify(rows));
      jobs.begin(home, "export", "elsewhere", {});
    },
  ],
];

for (const [how, ending] of endings) {
  test(`a hold on a share's row is let go of once when the row ends: ${how}`, () => {
    const { home, cleanup } = fixtureHome(`jobs-holds-${how.split(" ")[0]}`);
    try {
      const { key, released } = heldShare(home, "nggty");
      // Still waiting: kept, through the row's own changes (a step, another wait).
      jobs.step(home, key, "Waiting for its graphics to render. The link comes by itself.");
      jobs.wait(home, key, "The court-h effect is still rendering (5800 of 6045 frames): export again in a minute or two.");
      expect(released).toEqual([]);
      ending(home, key, "nggty");
      expect(released).toEqual([1]);
      // Never twice.
      jobs.begin(home, "export", "another", {});
      expect(released).toEqual([1]);
    } finally {
      cleanup();
    }
  });
}

test("a hold on a row that isn't live is let go of at once; held again under the same name, the one before goes", () => {
  const { home, cleanup } = fixtureHome("jobs-holds-at-once");
  try {
    const gone: string[] = [];
    jobs.whileLive(home, "share:none", "graphics waited on", () => gone.push("none"));
    expect(gone).toEqual(["none"]);
    const key = jobs.begin(home, "share", "p", {});
    jobs.whileLive(home, key, "graphics waited on", () => gone.push("first"));
    const stop = jobs.whileLive(home, key, "graphics waited on", () => gone.push("second"));
    expect(gone).toEqual(["none", "first"]);
    stop();
    stop();
    expect(gone).toEqual(["none", "first", "second"]);
    jobs.end(home, key);
    expect(gone).toEqual(["none", "first", "second"]);
  } finally {
    cleanup();
  }
});

test("a share's graphics kept waited on are waited on no more once its row ends", async () => {
  const { app, home, cleanup } = fixtureHome("jobs-holds-graphics");
  const id = app.store.create("nggty", { width: 1920, height: 1080, fps: 30 }).project.id;
  try {
    const dir = effects.folder(app.store, id, "court-e");
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(nodePath.join(dir, "scene.html"), "<p>court-e</p>");
    await app.store.update(id, "test", (project) => {
      project.tracks.push({ id: "t1", kind: "video", name: "V1", hidden: false, muted: false, locked: false } as unknown as (typeof project.tracks)[number]);
      project.media.push({ id: "m-e", name: "court-e", path: nodePath.join(home, "court-e.png"), kind: "image", duration: 10, width: 1920, height: 1080, fps: 30, has_audio: false, effect: "court-e" } as unknown as (typeof project.media)[number]);
      project.clips.push({ id: "c-e", type: "video", track: "t1", start: 0, duration: 300, media: "m-e", source_in: 0, speed: 1 } as unknown as (typeof project.clips)[number]);
    });
    effects.noteWait(app, id);
    const key = jobs.begin(home, "share", id, { export: {} });
    jobs.whileLive(home, key, "graphics waited on", effects.keepWaitedOn(app, id));
    expect(effects.graphicsWait(app, id)!.graphics[0]!.waited).toBe(true);
    jobs.settle(home, key, "failed", { error: "the same failure again and again" });
    expect(effects.graphicsWait(app, id)!.graphics[0]!.waited).toBe(false);
  } finally {
    cleanup();
  }
});
