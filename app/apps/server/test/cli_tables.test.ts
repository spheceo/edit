// Every `edit` list on an 80-column terminal: a line per row (none longer than 80), names cut first, low-value columns
// left out before anything wraps, channels by name, this machine named one way, and `*` said.

import { expect, test } from "bun:test";

import { channelWords, jobKeyShown, jobsTable, projectsOnChannel, projectsTable, shownJobs } from "../src/cli.ts";
import { clipMiddle, table, thisMachine } from "../src/cli_client.ts";
import { machinesTable, tasksTable, type Machine, type Task } from "../src/cli_farm.ts";
import { whereText } from "../src/cli_footage.ts";
import { scriptsTable } from "../src/cli_script.ts";
import { viewText } from "../src/cli_cache.ts";
import { thumbsTable } from "../src/cli_thumbs.ts";

const ROOM = 80;
const LONG = "“Grieving” Husband Has No Idea The Hitman He Hired Told Police EVERYTHING";
const now = Date.now();

function fits(text: string): string[] {
  const lines = text.split("\n");
  for (const line of lines) expect(line.length).toBeLessThanOrEqual(ROOM);
  return lines;
}

test("edit projects: channels by name, this machine by its name, * said, one line each", () => {
  const projects = [
    { id: "p1795378824613-3315", short: "kofvg", name: LONG, channel: "ch-6f892b77d1", cloud: true, here: false, locked_by: "Siphesihle’s MacBook Air M4", modified_ms: now - 9 * 86_400_000, machines: [{ machine: "Siphesihle’s MacBook Air", bytes: 1e9, complete: false, lastSeen: now }, { machine: thisMachine(), bytes: 2e9, complete: true, lastSeen: now }] },
    { id: "p1795378824613-1", short: "abcde", name: "Local one", channel: null, cloud: false, here: true, locked_by: null, modified_ms: now, machines: [] },
  ];
  const lines = fits(projectsTable(projects, new Map([["ch-6f892b77d1", "Sam's Compilations"]]), ROOM));
  expect(lines[0]).toMatch(/^id +name +channel +footage/u);
  expect(lines[1]).toContain("Sam's Compilations");
  expect(lines.join("\n")).not.toContain("ch-6f892b77d1");
  // This machine's name as the table shows it: cut in the middle when it's long (CI's runners' are).
  expect(lines[2]).toContain(thisMachine().slice(0, 8));
  expect(lines[2]).toMatch(/ only\b/u);
  expect(lines.join("\n")).not.toMatch(/\bhere\b/u);
  expect(lines.at(-1)).toBe("* holds part of its footage");
  // Nobody editing: the column isn't there.
  expect(projectsTable([{ ...projects[1]!, machines: [] }], new Map(), ROOM)).not.toContain("editing on");
});

test("edit project names its channel with its id; edit projects --channel takes a name in any case or an id (#64)", () => {
  const channels = [{ key: "ch-7e708cb98b", title: "Female Felons" }, { key: "ch-aa", title: "Cuffed & Caught", handle: "@cuffedandcaught" }, { key: "ch-bb", title: "Daily Interrogation" }];
  const names = new Map(channels.map((one) => [one.key, one.title]));
  expect(channelWords("ch-7e708cb98b", names)).toBe("Female Felons (ch-7e708cb98b)");
  expect(channelWords("ch-gone", names)).toBe("ch-gone");
  expect(channelWords(null, names)).toBe("none");
  const projects = [{ id: "p1", channel: "ch-7e708cb98b" }, { id: "p2", channel: "ch-aa" }, { id: "p3", channel: "ch-bb" }, { id: "p4", channel: null }, { id: "p5", channel: "ch-old" }];
  const ids = (wanted: string) => projectsOnChannel(projects, wanted, channels).map((one) => one.id);
  expect(ids("female felons")).toEqual(["p1"]);
  expect(ids("Cuffed & Caught")).toEqual(["p2"]);
  expect(ids("ch-bb")).toEqual(["p3"]);
  // A channel no longer listed is still found by its id.
  expect(ids("ch-old")).toEqual(["p5"]);
  expect(() => ids("Bodycam Weekly")).toThrow(/no channel is called Bodycam Weekly: Female Felons/u);
});

test("edit jobs, tasks and machines fit 80 columns", () => {
  const jobs = [{ key: "export:p1795378824613-3315:with-a-long-tail", short: "kofvg", kind: "export", state: "running", step: "rendering chunks of the long middle stretch", updated_ms: now, progress: 0.42, eta_s: 400, why: "waiting for room on the disk, 12 GB short of what it needs" }];
  fits(jobsTable(jobs, ROOM));
  const task: Task = {
    taskId: "t1", shortId: "r7gms", kind: "agent", projectId: "p1", projectName: LONG, what: "Please take this edit from its first pass to a finished cut with every note", state: "running",
    machine: "Siphesihle’s MacBook Air M4", pinned: null, progress: 0.3, step: "looking at the cut-ins one by one and fixing what's off", why: null, error: null, attempts: 1, owner: "Sphe",
    createdAt: now, startedAt: now - 60_000, endedAt: null, chunks: null, place: "1st on Siphesihle’s MacBook Air M4", turn: { model: "opus", effort: "high", budget_usd: 5, spent_usd: 0.84 },
  };
  const lines = fits(tasksTable([task, { ...task, shortId: "l6ihm", kind: "review", state: "failed", error: "the share's upload stopped: the network went away for too long" }], ROOM));
  expect(lines[1]).toMatch(/^r7gms +agent/u);
  const machine: Machine = {
    machineId: "m123456789abcdef",
    name: "Siphesihle’s MacBook Air M4", owner: "Sphe", mine: true, status: "up", kind: "mac", build: "nightly-110", platform: "darwin", cores: 10, memoryBytes: 16e9, gpu: null, encoders: ["hw-videotoolbox", "sw-x264"], claude: true, lastSeen: now,
    headroom: { idleSeconds: 600, userActive: false, load: 2.2, trend: "flat", availableBytes: 11e9, memory: "low", power: "battery" },
    footage: { totalBytes: 24e9, projects: [] }, running: [{ shortId: "r7gms", kind: "export", what: "Export", progress: 0.5 }],
  };
  const shown = fits(machinesTable([machine, { ...machine, name: "Siphesihle’s MacBook Air", status: "down" }], ROOM)).join("\n");
  // Two machines whose names differ at their ends stay told apart.
  expect(shown).toContain("Air M4");
  expect(shown).toContain("m1234567");
  expect(clipMiddle("Siphesihle’s MacBook Air M4", 12)).toBe("Siphes…ir M4");
});

test("edit jobs: each time says what it is, and what ended earlier waits for --all (#98)", () => {
  // Dec 4: an export's "6% · 17 min" was read as its time left; old done and failed rows stopped a polling loop early.
  const rows = [
    { key: "export:p1", short: "zegcy", kind: "export", state: "running", step: "rendering", progress: 0.06, eta_s: 1020, updated_ms: now - 19 * 60_000 },
    { key: "clean:p1", short: "zegcy", kind: "clean", state: "failed", error: "stopped", updated_ms: now - 3 * 3_600_000 },
    { key: "share:p2", short: "czs45", kind: "share", state: "done", step: "published", updated_ms: now - 2 * 60_000 },
  ];
  const { shown, hidden } = shownJobs(rows, false, now);
  expect(shown.map((one) => one.key)).toEqual(["export:p1", "share:p2"]);
  expect(hidden).toBe(1);
  expect(shownJobs(rows, true, now).shown).toHaveLength(3);
  const lines = fits(jobsTable(shown, ROOM, hidden));
  expect(lines[0]).toMatch(/\bleft\b.*\bchanged\b/u);
  expect(lines[1]).toContain("17 min left");
  expect(lines[1]).toContain("19m ago");
  expect(lines.at(-1)).toBe("1 that ended earlier: edit jobs --all");
  expect(jobsTable([], ROOM, 2)).toBe("No jobs under way (2 that ended earlier: edit jobs --all)");
});

test("edit footage where names this machine as the others do, its live figure", () => {
  const text = whereText({ here: { bytes: 6e8, complete: false }, where: [{ machine: thisMachine(), bytes: 9e9, complete: true, lastSeen: now }, { machine: "Siphesihle’s MacBook Air M4 with a long name", bytes: 1e9, complete: true, lastSeen: now - 60_000 }], whereError: null, pulling: null }, ROOM, now);
  const lines = fits(text);
  // Two machines can share a name prefix. Only the live row should replace the stale 9 GB report.
  expect(lines.some((line) => line.startsWith(thisMachine().slice(0, 8)) && line.includes("0.60 GB"))).toBe(true);
  expect(text).not.toContain("9.00 GB");
  expect(text).toContain("1.00 GB");
  expect(text).not.toMatch(/^Here/mu);
});

test("edit scripts, cache and thumbs fit 80 columns", () => {
  const script = { id: "b6b323fd-81c0-4d6e-9c1f-123456789abc", short: "eejan", title: LONG, channel: "ch-da04255dda", status: "ready", stage: null, revision: 3, reviewUrl: "https://feedback.spheceo.com/r/abcdefghijklmnop", reviewToken: null, reviewVersion: 2, proposalsCount: 2, building: false, sharing: null, editProject: null, updatedAt: now };
  const scripts = fits(scriptsTable([script], ROOM, new Map([["ch-da04255dda", "InternetJanitor"]]))).join("\n");
  expect(scripts).toContain("InternetJanitor");
  fits(viewText({ dir: "/x", free: 1e11, keepFree: 1e10, bytes: 1e9, areas: [{ area: "media", bytes: 1e9 }], projects: [{ id: "p1794436996566-38", name: LONG, bytes: 4.7e8, copies: 0, state: "done", opened: now - 19 * 86_400_000, why: "done, or not worked on in a week: goes at the next pass (its originals once R2 holds them)" }] } as never, now, ROOM).split("\n\n").slice(1, 3).join("\n"));
  fits(thumbsTable([{ id: "tmw0ux0ng-1x3ycw", rev: 1, summary: { title: LONG, run: "running", step: "drawing the second version with the red arrow over the car", render: "edit/thumbnails/x.png", images: 40, channel: "ch-6f892b77d1" }, updatedAt: now, updatedBy: "Sphe", createdBy: null }], new Map([["ch-6f892b77d1", "Sam's Compilations"]]), ROOM));
});

test("table: cut, then dropped, then cut to the floor; empty droppable columns go at any width", () => {
  const rows = [{ a: "x".repeat(40), b: "y".repeat(40), c: "z".repeat(30), d: "" }];
  // Wide enough: nothing cut, the empty droppable column gone.
  expect(table(rows, ["a", "b", "c", "d"], ["a", "b"], 200, ["d"])).toBe(`${"a".padEnd(40)}  ${"b".padEnd(40)}  c\n${"x".repeat(40)}  ${"y".repeat(40)}  ${"z".repeat(30)}`);
  // 60: a and b cut to 16 each would leave 16+2+16+2+30 = 66 > 60, so c goes, and a and b share what's left.
  const narrow = table(rows, ["a", "b", "c"], ["a", "b"], 60, ["c"]).split("\n");
  expect(narrow[0]).not.toContain("c");
  expect(narrow[1]!.length).toBeLessThanOrEqual(60);
  // Nothing left to drop: cut to 8.
  expect(table(rows, ["a", "b"], ["a", "b"], 10).split("\n")[1]).toBe("xxxxxxx…  yyyyyyy…");
});

test("edit jobs: an archive row shows its file's name, not its whole path; --json keeps the key (#144)", () => {
  const key = "archive:p1:/Users/sphe/Movies/Edit/exports/a-very-long-project-name-final-for-review.mp4";
  expect(jobKeyShown(key)).toBe("archive:p1:a-very-long-project-name-final-for-review.mp4");
  expect(jobKeyShown("export:p1")).toBe("export:p1");
});

test("a task's line says its share once and says almost done rather than a time that stops moving (#177)", async () => {
  const { leftWords, withoutShare } = await import("../src/progress.ts");
  expect(withoutShare("uploading 2.1 GB of 2.1 GB (96%)")).toBe("uploading 2.1 GB of 2.1 GB");
  expect(withoutShare("drawing frames")).toBe("drawing frames");
  const now = 1_000_000;
  expect(leftWords(0.96, now - 480_000, now)).toBe("almost done");
  expect(leftWords(0.5, now - 240_000, now)).toBe("about 4 min left");
  expect(leftWords(0.01, now - 1000, now)).toBe("");
});
