// Edit's rules with a number in them, held against the team's real Macs and against every state a Mac can be in
// (Nov 19: Edit kept a tenth of every disk free, which counted JJ's 494 GB Mac with 41 GB free as full; no audit
// worked the number out for a real machine). Fable's checks (rust-question.md section 5):
// - every free space from empty to full, not just today's: work is admitted, or refused with a line whose number is
//   enough (free that much and it's admitted);
// - rules of scale: more free room never gives a worse answer, and a bigger disk with the same free room never does;
// - the team's Macs, as their reports said on Nov 19, and the work they do (a 2 GB edit, JJ's 5.5 GB Midland file, a
//   53 GB case), each printed as a plain line a person can read before a number ships.

import { afterEach, expect, test } from "bun:test";

import * as headroom from "../src/headroom.ts";
import { chunkBudget } from "../src/export_farm.ts";
import { expectedBytes, exportNeed, reviewBytes, roomFor, roomShort } from "../src/exports.ts";
import * as localFirst from "../src/local_first.ts";
import * as memory from "../src/memory.ts";
import * as record from "../src/memory_record.ts";
import * as storage from "../src/storage.ts";

const GB = 1e9;
const GiB = 1024 ** 3;

/** The team's Macs (their reports, Nov 19). Marc's disk size isn't in his report: the Air's 494 GB, assumed. */
const MACS = [
  { who: "JJ's MacBook Pro", disk: 494 * GB, free: 41 * GB },
  { who: "Marc's MacBook Air", disk: 494 * GB, free: 113 * GB },
  { who: "Sphe's M4 Air", disk: 245 * GB, free: 17 * GB },
  { who: "kenobi (the test M1)", disk: 245 * GB, free: 24 * GB },
];
/** The work the team does: an edit's footage, JJ's biggest file this week, a two-hour compilation, a 53 GB case. */
const WORK = [2 * GB, 5.5 * GB, 12 * GB, 53 * GB];
const DISKS = [128, 245, 256, 494, 512, 1000, 2000].map((size) => size * GB);

const real = { ...storage.diskHooks };
afterEach(() => {
  Object.assign(storage.diskHooks, real);
  storage.resetRoom();
});

function onDisk(disk: number, free: number): void {
  storage.resetRoom();
  storage.diskHooks.free = () => free;
  storage.diskHooks.total = () => disk;
  storage.diskHooks.makeRoom = () => 0;
}

const admitted = (disk: number, free: number, bytes: number) => (onDisk(disk, free), storage.admit("/d", bytes, "This import") === null);
const kept = (disk: number, free: number, bytes: number) => (onDisk(disk, free), storage.roomFor("/d", bytes));

test("rules of scale: more free room never gives a worse answer, and a bigger disk with the same free room never does", () => {
  for (const ask of [admitted, kept]) {
    for (const bytes of WORK) {
      for (const disk of DISKS) {
        let before = false;
        for (let free = 0; free <= Math.min(disk, 150 * GB); free += GB) {
          const now = ask(disk, free, bytes);
          expect([ask.name, bytes, disk, free, before && !now]).toEqual([ask.name, bytes, disk, free, false]);
          before = now;
        }
      }
      for (let free = 0; free <= 150 * GB; free += 5 * GB) {
        let before = false;
        for (const disk of DISKS.filter((one) => one >= free)) {
          const now = ask(disk, free, bytes);
          expect([ask.name, bytes, free, disk, before && !now]).toEqual([ask.name, bytes, free, disk, false]);
          before = now;
        }
      }
    }
  }
});

test("from an empty disk to a full one, work is admitted or refused with a line whose number is enough", () => {
  for (const disk of DISKS) {
    for (const bytes of WORK) {
      for (let free = 0; free <= Math.min(disk, 80 * GB); free += GB) {
        onDisk(disk, free);
        const line = storage.admit("/d", bytes, "This import");
        if (line === null) continue;
        const needs = Number(/needs about ([\d.]+) GB free/u.exec(line)?.[1] ?? Number.NaN) * GB;
        expect([disk, free, bytes, Number.isFinite(needs)]).toEqual([disk, free, bytes, true]);
        // Do what it says (have that much free) and the work goes on.
        expect([disk, free, bytes, admitted(disk, needs + 0.05 * GB, bytes)]).toEqual([disk, free, bytes, true]);
      }
    }
  }
});

test("on the team's Macs: what Edit keeps free, and whether each kind of work is kept or streamed, said in plain words", () => {
  const lines: string[] = [];
  for (const mac of MACS) {
    const keep = storage.keepFreeFor(mac.disk);
    expect([mac.who, keep <= 15 * GB]).toEqual([mac.who, true]);
    const fits = WORK.filter((bytes) => kept(mac.disk, mac.free, bytes)).map((bytes) => `${bytes / GB} GB`);
    lines.push(`${mac.who}: keeps ${keep / GB} GB free, has ${mac.free / GB}; keeps here: ${fits.length > 0 ? fits.join(", ") : "nothing (it streams)"}`);
  }
  // JJ's 2 GB edit and his 5.5 GB recording are kept on his Mac (the old rule kept nothing there).
  expect(kept(494 * GB, 41 * GB, 5.5 * GB)).toBe(true);
  console.log(lines.join("\n"));
});

// Nov 25: a local-first project's YouTube download is kept whole here beside its working copy only with room for the
// copy over what Edit keeps free (script.ts `originalHere`); short, it goes on today's path (up, cut, let go here).
test("on the team's Macs: a YouTube download kept whole beside its working copy, or sent on today's path", () => {
  const lines: string[] = [];
  const sources = [30 * 60, 2 * 3600];
  for (const mac of MACS) {
    const whole = sources.filter((seconds) => kept(mac.disk, mac.free, localFirst.workingRoom(seconds))).map((seconds) => `${seconds / 60} min`);
    lines.push(`${mac.who}: has ${mac.free / GB} GB free; a working copy is about ${(localFirst.workingRoom(30 * 60) / GB).toFixed(2)} GB for 30 min, ${(localFirst.workingRoom(7200) / GB).toFixed(1)} GB for 2 h; kept whole: ${whole.length > 0 ? whole.join(", ") : "none (today's path)"}`);
  }
  // JJ, Marc and kenobi keep a two-hour source whole; Sphe's M4 (17 GB free, 15 kept) keeps a 30-minute one and sends a
  // two-hour one on today's path; a Mac at the 15 GB Edit keeps free sends everything on today's path.
  for (const who of ["JJ's MacBook Pro", "Marc's MacBook Air", "kenobi (the test M1)"]) {
    const mac = MACS.find((one) => one.who === who)!;
    expect([who, kept(mac.disk, mac.free, localFirst.workingRoom(7200))]).toEqual([who, true]);
  }
  expect(kept(245 * GB, 17 * GB, localFirst.workingRoom(30 * 60))).toBe(true);
  expect(kept(245 * GB, 17 * GB, localFirst.workingRoom(7200))).toBe(false);
  expect(kept(245 * GB, 15 * GB, localFirst.workingRoom(30 * 60))).toBe(false);
  console.log(lines.join("\n"));
});

/**
 * The footage of the project open here is work (Nov 20): kept down to the work's floor and a gigabyte, every other
 * copy down to the cache's 15 GB. The team's Macs as their reports said (Sphe's M4 ran at 12–18 GB free all week, so
 * every open project streamed for the whole session), an 8 GB M1 and a nearly full disk.
 */
const OPEN_MACS = [
  { who: "JJ's MacBook Pro", disk: 494 * GB, free: 41 * GB, memory: 16 * 2 ** 30 },
  { who: "Sphe's M4 Air at its lowest", disk: 245 * GB, free: 12 * GB, memory: 16 * 2 ** 30 },
  { who: "Sphe's M4 Air at its highest", disk: 245 * GB, free: 18 * GB, memory: 16 * 2 ** 30 },
  { who: "an 8 GB M1", disk: 245 * GB, free: 10 * GB, memory: 8 * 2 ** 30 },
  { who: "a nearly full disk", disk: 245 * GB, free: 4 * GB, memory: 16 * 2 ** 30 },
];
const FOOTAGE = [2 * GB, 5.5 * GB, 12 * GB];

test("an open project's footage is kept down to the work's floor, every other copy to the cache's; more free room never keeps less, and the open project is never worse off", () => {
  storage.openHooks.now = () => 1_000_000;
  try {
    storage.noteOpenFootage("open", ["edit/proxies/open.mp4"]);
    // On this machine: the open project's floor is the work's and a gigabyte, the rest the cache's.
    expect(storage.footageFloor("/d", "edit/proxies/open.mp4")).toBe(storage.CACHE_FLOOR_BYTES);
    expect(storage.footageFloor("/d", "edit/proxies/other.mp4")).toBe(storage.cacheFloor("/d"));
    expect(storage.footageFloor("/d", "edit/proxies/open.mp4")).toBeLessThanOrEqual(storage.footageFloor("/d", "edit/proxies/other.mp4"));
    // Closed for longer than ten minutes (the editor says nothing of it): back to the cache's floor.
    storage.openHooks.now = () => 1_000_000 + 11 * 60_000;
    expect(storage.footageFloor("/d", "edit/proxies/open.mp4")).toBe(storage.cacheFloor("/d"));
    // Still open by the editor's word (opened.ts): kept as work.
    storage.openHooks.isOpen = (id) => id === "open";
    expect(storage.footageFloor("/d", "edit/proxies/open.mp4")).toBe(storage.CACHE_FLOOR_BYTES);
  } finally {
    storage.openHooks.now = () => Date.now();
    storage.openHooks.isOpen = () => false;
  }
  // Rules of scale, on Macs of 8 GB and of more: more free room never keeps less of either.
  for (const memory of [8 * 2 ** 30, 16 * 2 ** 30]) {
    const open = storage.cacheFloorBytesFor(memory);
    expect(open).toBeLessThanOrEqual(storage.keepFreeFor(245 * GB));
    let before = -1;
    for (let free = 0; free <= 150 * GB; free += GB) {
      const kept = Math.max(0, free - open);
      expect([memory, free, kept >= before]).toEqual([memory, free, true]);
      before = kept;
    }
  }
  const lines: string[] = [];
  for (const mac of OPEN_MACS) {
    const open = storage.cacheFloorBytesFor(mac.memory);
    const other = storage.keepFreeFor(mac.disk);
    const roomOpen = Math.max(0, mac.free - open);
    const roomOther = Math.max(0, mac.free - other);
    const fits = (room: number) => FOOTAGE.filter((bytes) => bytes <= room).map((bytes) => `${bytes / GB} GB`);
    const said = (room: number) => (fits(room).length > 0 ? `${fits(room).join(", ")} fit` : "nothing (it streams)");
    lines.push(`${mac.who} (${mac.disk / GB} GB disk, ${mac.free / GB} free): the open project's footage kept down to ${open / GB} GB free, ${(roomOpen / GB).toFixed(1)} GB of room, ${said(roomOpen)}; other projects' down to ${other / GB} GB, ${(roomOther / GB).toFixed(1)} GB, ${said(roomOther)}`);
  }
  // The M4 at its lowest keeps an open project's whole 2 GB and 5.5 GB edits (it kept none before).
  expect(Math.max(0, 12 * GB - storage.cacheFloorBytesFor(16 * 2 ** 30))).toBeGreaterThanOrEqual(5.5 * GB);
  console.log(lines.join("\n"));
});

test("whole copies' fills beside a play, by the line's measured speed: four at rest and while a play holds, fewer while one is shown, the next minute's files always", async () => {
  const { fillsWhilePlaying } = await import("../src/cloud_blocks.ts");
  const lines: string[] = [];
  let before = -1;
  for (const mbit of [0, 4, 8, 20, 50, 200]) {
    const playing = fillsWhilePlaying(mbit === 0 ? null : mbit * 1e6);
    // A faster line never gets fewer.
    expect([mbit, playing >= before]).toEqual([mbit, true]);
    before = playing;
    lines.push(`${mbit === 0 ? "not measured" : `${mbit} Mbit/s`}: at rest 4 fills, held on its spinner 4, playing ${playing}${playing === 0 ? " (only the next minute's files, one at a time)" : " (and the next minute's files, at least one)"}`);
  }
  console.log(lines.join("\n"));
});

// Nov 30: memory's levels (memory.ts `levelOf`) and what heavy work needs beside it (headroom.ts `decide`), on the
// team's machines: ok, low (no heavy work starts) or tight (Edit lets go of what it keeps warm; even the first export
// waits, ten minutes at most). More memory available never gives a worse level.
const MEMORY = [
  { who: "kenobi (the test M1)", total: 8 * GiB },
  { who: "Sphe's M4 Air", total: 16 * GiB },
  { who: "JJ's MacBook Pro (M4 Pro)", total: 24 * GiB },
  // Its memory isn't in a report here: assumed.
  { who: "mandalorian (Linux)", total: 32 * GiB },
];

test("memory on the team's machines: ok, low or tight by what's available now, and what a farm export needs", () => {
  const lines: string[] = [];
  const rank = { ok: 0, low: 1, tight: 2 };
  for (const machine of MEMORY) {
    let before = 2;
    let lowUnder = 0;
    let tightUnder = 0;
    for (let available = 0; available <= machine.total; available += 0.25 * GiB) {
      const level = memory.levelOf(memory.calm, { pressure: 1, availableBytes: available, totalBytes: machine.total });
      expect([machine.who, available, rank[level] <= before]).toEqual([machine.who, available, true]);
      before = rank[level];
      if (level === "tight") tightUnder = available + 0.25 * GiB;
      if (level !== "ok") lowUnder = available + 0.25 * GiB;
    }
    const needs = record.DEFAULT_ESTIMATES.export! + headroom.RESERVE_BYTES;
    lines.push(`${machine.who} (${machine.total / GiB} GB): tight under ${tightUnder / GiB} GB available, low under ${lowUnder / GiB} GB; a farm export (${record.DEFAULT_ESTIMATES.export! / GiB} GB until learned) needs ${needs / GiB} GB available`);
  }
  console.log(lines.join("\n"));
});

// Nov 30: the chunk cache (export_farm.ts) is a quarter of the room over what Edit keeps free, at most 8 GB: a cache,
// never room taken from footage.
test("on the team's Macs: what the chunk cache may hold, and more room never holds less", () => {
  const lines: string[] = [];
  for (const mac of MACS) {
    const budget = chunkBudget(mac.free, 0);
    expect([mac.who, budget <= Math.max(0, mac.free - 15 * GB)]).toEqual([mac.who, true]);
    lines.push(`${mac.who}: has ${mac.free / GB} GB free; the chunk cache may hold ${(budget / GB).toFixed(1)} GB`);
  }
  expect(chunkBudget(17 * GB, 0)).toBeCloseTo(0.5 * GB, -6);
  expect(chunkBudget(10 * GB, 0)).toBe(0);
  let before = 0;
  for (let free = 0; free <= 150 * GB; free += GB) {
    const now = chunkBudget(free, 0);
    expect(now >= before).toBe(true);
    before = now;
  }
  console.log(lines.join("\n"));
});

// #37, Dec 1: an export's room, one sum at its start and as it begins (exports.ts `exportNeed`), on the team's Macs and
// on kenobi that evening (5.6 GB free, then 7.9 after 1.8 GB was freed by hand): a 47-minute share at 1080p, high,
// reckoned by its pixels the first time, then by its last export here (1.5 GB, a quarter more for what changed).
test("on the team's Macs: the room a 47-minute share asks for, the same at its start and as it begins, and more free room never waits where less went", () => {
  const plan = { start: 0, end: 47.6 * 60 * 30, width: 1920, height: 1080, audio: true };
  const high = { format: "h264", quality: "high", target_mb: null } as never;
  const review = reviewBytes(47.6 * 60);
  const first = { bytes: expectedBytes(high, plan, 30, null), review, restore: 0 };
  const again = { bytes: expectedBytes(high, plan, 30, { size: 1.5 * GB, fps: 30, chunks: [{ frames: plan.end }] }), review, restore: 0 };
  const oneDisk = () => 1;
  const goes = (sizes: typeof first, free: number) => roomFor(sizes, "/cache", "/out", () => free, oneDisk) === null;
  const lines: string[] = [];
  for (const mac of [...MACS, { who: "kenobi, Dec 1 at 98%", disk: 245 * GB, free: 5.6 * GB }, { who: "kenobi, Dec 1 after 1.8 GB freed", disk: 245 * GB, free: 7.9 * GB }]) {
    const said = (sizes: typeof first) => {
      const need = exportNeed(sizes, "/cache", "/out", oneDisk)[0]!.bytes;
      // The start's word and the check as it begins agree.
      expect([mac.who, goes(sizes, mac.free)]).toEqual([mac.who, roomShort(sizes, 0, "/cache", "/out", () => mac.free, oneDisk) <= 0]);
      return `${(need / GB).toFixed(1)} GB, ${goes(sizes, mac.free) ? "starts" : "waits for room (the cache's resting copies asked first)"}`;
    };
    lines.push(`${mac.who} (${mac.free / GB} GB free): the first share needs ${said(first)}; after a 1.5 GB export of it, ${said(again)}`);
  }
  // kenobi's evening: at 7.9 GB free the reckoned share still waits, now saying so at its start in the same words as
  // when it begins (it started, then failed in seconds); once it has exported here it starts.
  expect(goes(first, 7.9 * GB)).toBe(false);
  expect(goes(again, 7.9 * GB)).toBe(true);
  for (const sizes of [first, again]) {
    let before = false;
    for (let free = 0; free <= 30 * GB; free += 0.1 * GB) {
      const now = goes(sizes, free);
      expect([free, before && !now]).toEqual([free, false]);
      before = now;
    }
  }
  console.log(lines.join("\n"));
});

// Dec 2, #26: what Edit asks of V2's cloud by itself at a time for its effects (effects.ts `bringTurn`): two projects,
// four effects each. Until then every project's every effect was asked at once as Edit started (kenobi, 8 GB: 441
// Convex queries and 472 downloads in ten seconds, 390 of them answered that the sign-in couldn't be checked).
test("on the team's machines: effects asked of V2's cloud by Edit itself a few at a time, a project worked on here at once", async () => {
  const effects = await import("../src/effects.ts");
  expect(effects.PROJECTS_AT_ONCE * effects.EFFECTS_AT_ONCE).toBeLessThanOrEqual(8);
  const lines = MEMORY.map((machine) => `${machine.who} (${machine.total / GiB} GB): ${effects.PROJECTS_AT_ONCE} projects' effects at a time, ${effects.EFFECTS_AT_ONCE} of each at once (at most ${effects.PROJECTS_AT_ONCE * effects.EFFECTS_AT_ONCE} asks); a project open or the agent's on it: all of its at once, no wait`);
  console.log(lines.join("\n"));
});

// Dec 2, #48: pages one effect's render draws in (effects.ts `renderPagesFor`). A Mac's WebKit page keeps about two
// cores busy (its canvas, and its PNGs made beside it), so a render takes a quarter of the cores, as many as the memory
// free then holds; Chrome (maps, a render WebKit let down) as before, and Linux's WebKit (Dec 3) as many as its Chrome.
// More cores or more memory free never draws in fewer; never fewer than two.
test("on the team's machines: the pages an effect's render draws in, by cores and the memory free then", async () => {
  const effects = await import("../src/effects.ts");
  const cores: Record<string, number> = { "kenobi (the test M1)": 8, "Sphe's M4 Air": 10, "JJ's MacBook Pro (M4 Pro)": 12, "mandalorian (Linux)": 32 };
  const lines: string[] = [];
  for (const machine of MEMORY) {
    const platform = machine.who.includes("Linux") ? "linux" : "darwin";
    const at = (share: number, map = false) =>
      effects.renderPagesFor({ platform, cores: cores[machine.who]!, totalBytes: machine.total, availableBytes: share * machine.total, webkit: !map, map });
    let before = 0;
    for (let share = 0; share <= 1; share += 0.05) {
      const now = at(share);
      expect([machine.who, share, now >= before, now >= 2, now <= effects.MOST_WEBKIT_PAGES]).toEqual([machine.who, share, true, true, true]);
      before = now;
    }
    expect(at(0.5, true)).toBeLessThanOrEqual(2);
    if (platform === "linux") expect(at(1)).toBe(2);
    const was = platform === "linux" ? 2 : machine.total >= 16 * GiB ? 4 : 2;
    lines.push(`${machine.who} (${machine.total / GiB} GB, ${cores[machine.who]} cores): was ${was} pages; now ${[0.2, 0.35, 0.5].map((share) => `${at(share)} with ${(share * machine.total / GiB).toFixed(1)} GB free`).join(", ")}; a map's ${at(0.5, true)}`);
  }
  console.log(lines.join("\n"));
});

test("on the team's Macs: whether a clean goes or is refused as it starts, how long its chunks stay, and how long --wait waits out a restart", async () => {
  const { cleanNeed, cleanRefusal } = await import("../src/clean.ts");
  const { CLEAN_CHUNKS_KEEP_MS } = await import("../src/cache_cleanup.ts");
  const { RESTART_WAIT_MS } = await import("../src/cli_clean.ts");
  // An hour-long 40 GB bodycam with 5 minutes played; a 12 GB two-hour compilation cleaned where it plays (an hour); 5z2se's whole 4 GB source.
  const CLEANS = [
    { what: "40 GB hour, 5 min played", need: cleanNeed(40 * GB, 3600, [[600, 900]], 0, 0) },
    { what: "12 GB 2 h, an hour played", need: cleanNeed(12 * GB, 7200, [[0, 3600]], 0, 0) },
    { what: "4 GB whole", need: cleanNeed(4 * GB, 1035, [], 0, 0) },
  ];
  // More free room never refuses what less let go.
  for (const { need } of CLEANS) {
    for (const disk of DISKS) {
      let before = false;
      for (let free = 0; free <= Math.min(disk, 150 * GB); free += GB) {
        onDisk(disk, free);
        const now = cleanRefusal("/d", need) === null;
        expect(before && !now).toBe(false);
        before = now;
      }
    }
  }
  const lines: string[] = [];
  for (const mac of MACS) {
    onDisk(mac.disk, mac.free);
    const said = CLEANS.map(({ what, need }) => `${what} needs ${(need / GB).toFixed(1)} GB, ${cleanRefusal("/d", need) === null ? "goes" : "refused"}`);
    lines.push(`${mac.who} (${mac.free / GB} GB free): ${said.join("; ")}; its chunks kept ${CLEAN_CHUNKS_KEEP_MS / (24 * 3600_000)} days after a clean last used them; --wait waits ${RESTART_WAIT_MS / 60_000} min for Edit to come back`);
  }
  console.log(lines.join("\n"));
});

// Dec 6: what a project in work gives up when the disk is short (cache_cleanup.ts), how long R2's word about an
// original stands, and when a media folder no project uses goes whole. A resting project opened in the last 3 days
// gives up its originals R2 holds whose proxy is here only below what Edit keeps free (czs45: 23.6 GB of them on top
// of their proxies); more free room never gives up more.
test("on the team's Macs: when a project opened lately gives up its originals, how long R2's word stands, and when an unused media folder goes whole", async () => {
  const { ANSWER_STANDS_MS, UNUSED_FOLDER_MS } = await import("../src/cache_cleanup.ts");
  const givesUp = (disk: number, free: number) => (onDisk(disk, free), free < storage.keepFreeBytes("/d"));
  for (const disk of DISKS) {
    let before = true;
    for (let free = 0; free <= Math.min(disk, 150 * GB); free += GB) {
      const now = givesUp(disk, free);
      expect([disk, free, now && !before]).toEqual([disk, free, false]);
      before = now;
    }
  }
  expect(ANSWER_STANDS_MS).toBe(24 * 3600_000);
  expect(UNUSED_FOLDER_MS).toBe(30 * 24 * 3600_000);
  const lines = MACS.map((mac) => {
    const keep = (onDisk(mac.disk, mac.free), storage.keepFreeBytes("/d"));
    return `${mac.who} (${mac.free / GB} GB free, keeps ${keep / GB}): a resting project opened lately ${givesUp(mac.disk, mac.free) ? "gives up its originals R2 holds whose proxy is here" : "keeps its originals"}, and its copies of footage no clip plays ${mac.free < keep ? "go" : "stay"}; R2's word stands ${ANSWER_STANDS_MS / 3600_000} h (200 asks a pass at most, each original once a day); an unused media folder goes whole after ${UNUSED_FOLDER_MS / (24 * 3600_000)} days`;
  });
  console.log(lines.join("\n"));
});
