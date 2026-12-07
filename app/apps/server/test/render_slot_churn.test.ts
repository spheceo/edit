// An export waiting on several big graphics (#73, Dec 4: nggty's review sat at 0% for over an hour while court-e and
// court-h took turns in the render slot and court-j waited behind them). The slot's order is checked on a moved clock
// with the real `Turns` (helpers/render_slot_sim.ts); what the export says it waits on with effects.ts itself, its
// Chrome a fake that never draws.

import { afterAll, expect, spyOn, test } from "bun:test";
import fs from "node:fs";
import { join } from "node:path";

import * as devtools from "../src/chrome_devtools.ts";
import * as effects from "../src/effects.ts";
import * as exportSteps from "../src/export_steps.ts";
import * as waits from "../src/waits.ts";
import * as memory from "../src/memory.ts";
import { fixtureHome } from "./helpers/home.ts";
import { simulate, type SimEvent, type SimRender } from "./helpers/render_slot_sim.ts";

const MIN = 60_000;

/** nggty's three graphics as Dec 4 had them (court-j's length a guess: it never started). */
const nggty = (urgent: boolean, active = false): SimRender[] => [
  { name: "court-e", project: "nggty", frames: 2925, urgent, active },
  { name: "court-h", project: "nggty", frames: 6045, urgent, active },
  { name: "court-j", project: "nggty", frames: 3000, urgent, active },
];

/** Another project's renders, all asked a minute before the export (5z2se's key lines, #53): each waits long enough to count as waited on. */
const backlog = (count: number, frames: number): SimRender[] => Array.from({ length: count }, (_, n) => ({ name: `key-${n + 1}`, project: "5z2se", frames, askedAt: -MIN }));

/** A project someone works on here (its editor open), with renders of its own. */
const worked = (count: number, frames: number): SimRender[] => Array.from({ length: count }, (_, n) => ({ name: `w-${n + 1}`, project: "open", frames, active: true }));

/** A share's waits (reviews.ts): 20 minutes waited on, then its next try 1, 5, 15, then every 30 minutes on. */
function shareTries(names: string[], kept: boolean): SimEvent[] {
  const events: SimEvent[] = [{ at: 0, run: (renders) => names.forEach((name) => (renders.get(name)!.urgent = true)) }];
  let at = 0;
  for (const gap of [1, 5, 15, 30, 30, 30, 30, 30, 30, 30]) {
    at += 20 * MIN;
    // Kept waited on between its tries (effects.ts `keepWaitedOn`), or let go of as before #73.
    if (!kept) events.push({ at, run: (renders) => names.forEach((name) => (renders.get(name)!.urgent = false)) });
    at += gap * MIN;
    events.push({ at, run: (renders) => names.forEach((name) => (renders.get(name)!.urgent = true)) });
  }
  return events;
}

const NAMES = ["court-e", "court-h", "court-j"];
const ready = (finished: Record<string, number | null>) => Math.max(...NAMES.map((name) => finished[name] ?? Number.POSITIVE_INFINITY));
const options = { fps: 2, loadMs: 15_000, untilMs: 10 * 3600_000 };

test("an export's graphics alone in the slot draw one after another: no handoffs, no pages loaded again", async () => {
  const out = await simulate(nggty(true), [], options);
  expect(out.handoffs).toBe(0);
  expect(out.order.map((one) => one.name)).toEqual(NAMES);
});

test("beside another project's long-waiting backlog, an export's graphics never take turns among themselves, and the backlog gets one turn each time it has gone without for half an hour (#73: 30 handoffs and 9 alternations before)", async () => {
  const out = await simulate([...nggty(true), ...backlog(24, 900)], [], options);
  expect(out.alternations.nggty ?? 0).toBe(0);
  // In the order asked: each starts once the one before it is done.
  const firsts = NAMES.map((name) => out.order.findIndex((one) => one.name === name));
  const lasts = NAMES.map((name) => out.order.findLastIndex((one) => one.name === name));
  expect(firsts[1]!).toBeGreaterThan(lasts[0]!);
  expect(firsts[2]!).toBeGreaterThan(lasts[1]!);
  // The backlog isn't starved: it gets a turn at least every 35 minutes while the export waits (one per half hour without).
  const backlogTurns = out.order.filter((one) => one.project === "5z2se" && one.at > 0 && one.at < ready(out.finishedAt));
  expect(backlogTurns.length).toBeGreaterThanOrEqual(2);
  expect(backlogTurns.length).toBeLessThanOrEqual(5);
  // Measured with this file's numbers: 6 handoffs (30 before), ready at 114 minutes (183 before; 101 alone).
  expect(out.handoffs).toBeLessThanOrEqual(8);
  expect(ready(out.finishedAt)).toBeLessThan(125 * MIN);
});

test("a share's graphics kept waited on between its tries go ahead of an open project's renders; let go of, they lose the slot for each gap (#73: ready at 182 minutes, not 115)", async () => {
  const lapsed = await simulate([...nggty(false), ...worked(12, 1500)], shareTries(NAMES, false), options);
  const kept = await simulate([...nggty(false), ...worked(12, 1500)], shareTries(NAMES, true), options);
  expect(kept.alternations.nggty ?? 0).toBe(0);
  expect(ready(kept.finishedAt)).toBeLessThan(ready(lapsed.finishedAt) - 30 * MIN);
  // Kept, it's as if waited on throughout: the open project gets a turn only once it has gone without for half an hour.
  const open = kept.order.filter((one) => one.project === "open" && one.at < ready(kept.finishedAt));
  expect(open.length).toBeLessThanOrEqual(Math.ceil(ready(kept.finishedAt) / (30 * MIN)));
  for (let at = 1; at < open.length; at++) expect(open[at]!.at - open[at - 1]!.at).toBeGreaterThanOrEqual(30 * MIN);
});

test("a render that gave way goes on before its project's renders that never started, whatever their standing then (#73)", async () => {
  // Not waited on at all (a share between its tries before the fix): the project's renders still go in the order asked.
  const out = await simulate([...nggty(false), ...backlog(24, 900)], [], options);
  expect(out.alternations.nggty ?? 0).toBe(0);
});

// ---------------------------------------------------------------------------
// What an export waiting on its graphics says of them (`graphicsWait`): each by name, where it is and why, and a time
// left only from measured rates.

const opening = spyOn(devtools, "open");
afterAll(() => opening.mockRestore());

test("an export waiting on its graphics says each one's state and why, waited on between a share's tries until let go, with no time left it hasn't measured", async () => {
  const { app, cleanup } = fixtureHome("render-slot-graphics-wait");
  const id = app.store.create("nggty", { width: 1920, height: 1080, fps: 30 }).project.id;
  let letGo = (_error: Error) => {};
  try {
    for (const name of ["court-e", "court-h"]) {
      const dir = effects.folder(app.store, id, name);
      fs.mkdirSync(dir, { recursive: true });
      fs.writeFileSync(join(dir, "scene.html"), `<p>${name}</p>`);
    }
    await app.store.update(id, "test", (project) => {
      project.tracks.push({ id: "t1", kind: "video", name: "V1", hidden: false, muted: false, locked: false } as unknown as (typeof project.tracks)[number]);
      for (const [at, name] of ["court-e", "court-h"].entries()) {
        project.media.push({ id: `m-${name}`, name, path: join(app.store.home, `${name}.png`), kind: "image", duration: 10, width: 1920, height: 1080, fps: 30, has_audio: false, effect: name } as unknown as (typeof project.media)[number]);
        project.clips.push({ id: `c-${name}`, type: "video", track: "t1", start: at * 300, duration: 300, media: `m-${name}`, source_in: 0, speed: 1 } as unknown as (typeof project.clips)[number]);
      }
    });
    effects.noteWait(app, id);
    let wait = effects.graphicsWait(app, id)!;
    expect(wait.graphics.map((one) => [one.name, one.state, one.waited, one.frames])).toEqual([
      ["court-e", "not started", false, 300],
      ["court-h", "not started", false, 300],
    ]);
    expect(wait.eta_s).toBeNull();

    // A share waiting for its next try keeps them waited on; its end lets them go.
    effects.keepWaitedOn(app, id);
    expect(effects.graphicsWait(app, id)!.graphics.every((one) => one.waited)).toBe(true);
    effects.stopKeeping(id);
    expect(effects.graphicsWait(app, id)!.graphics.some((one) => one.waited)).toBe(false);

    // court-e takes the slot (its pages never open here) and court-h waits behind it.
    const opened: string[] = [];
    opening.mockImplementation((() => {
      opened.push("open");
      if (opened.length === 1) return new Promise((_resolve, reject) => (letGo = reject));
      return Promise.reject(new Error("its page is broken"));
    }) as unknown as typeof devtools.open);
    effects.renderNow(app, id, "court-e").catch(() => {});
    while (opened.length === 0) await Bun.sleep(5);
    effects.renderNow(app, id, "court-h").catch(() => {});
    await Bun.sleep(20);
    wait = effects.graphicsWait(app, id)!;
    expect(wait.graphics.map((one) => [one.name, one.state, one.why])).toEqual([
      ["court-e", "preparing", "opening its pages and reading what it needs"],
      ["court-h", "queued", "waiting behind the court-e effect's render"],
    ]);
    // Nothing measured of either: no time said.
    expect(wait.eta_s).toBeNull();
    expect(effects.graphicsWaitLine(wait)).toBe("waiting on 2 graphics: court-e preparing 0/300 (opening its pages and reading what it needs); court-h queued 0/300 (waiting behind the court-e effect's render)");

    // What `edit export --wait` hears of an export held for its graphics: each by name and state, the data the agent reads.
    const held = exportSteps.waitBegins(id, join(app.store.home, "out.mp4"));
    (app as unknown as { exports: unknown }).exports = { activity: () => [] };
    try {
      const said = await waits.check(app, { what: "export", project: id, since: Date.now() });
      expect(said.state).toBe("pending");
      expect(said.line).toBe("queued: waiting on 2 graphics: court-e preparing 0/300 (opening its pages and reading what it needs); court-h queued 0/300 (waiting behind the court-e effect's render)");
      expect((said.data as { graphics: effects.Prerequisite[] }).graphics.map((one) => one.state)).toEqual(["preparing", "queued"]);
      expect((said.data as { eta_s: number | null }).eta_s).toBeNull();
    } finally {
      exportSteps.waitEnds(id, held);
    }

    // Memory nearly out (headroom's "tight"): Edit lets go of what it keeps warm, never a render's turn or its place.
    await memory.letGo("tight");
    expect(effects.graphicsWait(app, id)!.graphics.map((one) => one.state)).toEqual(["preparing", "queued"]);
  } finally {
    effects.cancelRender(id);
    letGo(new Error("its page is broken"));
    await Bun.sleep(50);
    cleanup();
  }
}, 30_000);

test("low memory changes how many pages a render draws in, never below two on a Mac, and nothing about who holds the slot", () => {
  const air = { platform: "darwin", cores: 8, totalBytes: 8 * 2 ** 30, webkit: true, map: false };
  // An 8 GB M1 Air: two pages by its cores, with memory plenty or nearly gone alike.
  expect(effects.renderPagesFor({ ...air, availableBytes: 4 * 2 ** 30 })).toBe(2);
  expect(effects.renderPagesFor({ ...air, availableBytes: 0.3 * 2 ** 30 })).toBe(2);
  // A bigger Mac draws in fewer pages as memory goes, two at least.
  const big = { platform: "darwin", cores: 24, totalBytes: 32 * 2 ** 30, webkit: true, map: false };
  expect(effects.renderPagesFor({ ...big, availableBytes: 16 * 2 ** 30 })).toBe(6);
  expect(effects.renderPagesFor({ ...big, availableBytes: 1.5 * 2 ** 30 })).toBe(2);
});
