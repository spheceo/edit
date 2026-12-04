import { expect, test } from "bun:test";
import * as fs from "node:fs";

import { Ledger, classifyCache, classifyMedia, rootsOf, walk, walkSync } from "../src/ledger.ts";
import * as storage from "../src/storage.ts";
import { fixtureHome } from "./helpers/home.ts";

const GB = 1e9;

/** Runs `body` with this disk's free space and size, the cleaner's room-making stood in for. */
function onDisk<T>(disk: { free: () => number; total: number; makeRoom?: (wanted: number) => number }, body: () => T): T {
  const realFree = storage.diskHooks.free;
  const realTotal = storage.diskHooks.total;
  const realRoom = storage.diskHooks.makeRoom;
  const realRoomAsync = storage.diskHooks.makeRoomAsync;
  storage.resetRoom();
  storage.diskHooks.free = disk.free;
  storage.diskHooks.total = () => disk.total;
  storage.diskHooks.makeRoom = disk.makeRoom ?? (() => 0);
  storage.diskHooks.makeRoomAsync = async (wanted) => (disk.makeRoom ?? (() => 0))(wanted);
  const restore = () => {
    storage.diskHooks.free = realFree;
    storage.diskHooks.total = realTotal;
    storage.diskHooks.makeRoom = realRoom;
    storage.diskHooks.makeRoomAsync = realRoomAsync;
    storage.resetRoom();
  };
  let result: T;
  try {
    result = body();
  } catch (error) {
    restore();
    throw error;
  }
  if (result instanceof Promise) return result.finally(restore) as T;
  restore();
  return result;
}

test("Edit keeps 15 GB free on any disk; copies kept to play sooner stop there, never under the cache's hard floor", () => {
  // A 128 GB Mac, kenobi's 245 GB, JJ's 494 GB, a 2 TB disk and one of unknown size: 15 GB each (a share of the disk
  // counted JJ's 41 GB free as full, Nov 19, and broke the rule that a bigger disk is never worse off).
  for (const total of [128 * GB, 245 * GB, 494 * GB, 2000 * GB, Number.NaN]) {
    onDisk({ free: () => 100 * GB, total }, () => {
      expect(storage.keepFreeBytes("/x")).toBe(15 * GB);
      expect(storage.cacheFloor("/x")).toBe(15 * GB);
    });
  }
  // A whole copy on the M4 with 12 GB free of 245: short by 3 GB plus its size, so it streams.
  onDisk({ free: () => 12 * GB, total: 245 * GB }, () => expect(storage.spare("/x", 0, storage.cacheFloor("/x"))).toBe(-3 * GB));
  // The hard floors stay what writes in flight keep.
  expect(storage.CACHE_FLOOR_BYTES).toBe(storage.WORK_FLOOR_BYTES + 1 * GB);
  expect(storage.cacheFloor("/x")).toBeGreaterThanOrEqual(storage.CACHE_FLOOR_BYTES);
});

test("the disk's room: what's free less every write's claim and a new one's need, over its floor; the cleaner asked at most every few minutes", async () => {
  onDisk({ free: () => 3 * GB, total: 100 * GB }, () => {
    expect(storage.spare("/x", 1 * GB)).toBe(1 * GB);
    const one = storage.claim(0.5 * GB);
    expect(storage.spare("/x", 1 * GB)).toBe(0.5 * GB);
    // Its own claim isn't counted against it, and it shrinks as it writes.
    expect(storage.spare("/x", 1 * GB, storage.FREE_FLOOR_BYTES, one)).toBe(1 * GB);
    one.bytes = 0.1 * GB;
    expect(storage.claimedBytes()).toBe(0.1 * GB);
    one.release();
    expect(storage.claimedBytes()).toBe(0);
    // Work that fills the disk as it goes leaves room for macOS's swap files too, and copies kept only to play
    // sooner a gigabyte more again, for work that can't stream (kenobi, Nov 17: a swap file took 0.9 GB at once).
    expect(storage.WORK_FLOOR_BYTES).toBe(storage.FREE_FLOOR_BYTES + storage.SWAP_ROOM_BYTES);
    expect(storage.SWAP_ROOM_BYTES).toBeGreaterThanOrEqual(1 * GB);
    expect(storage.spare("/x", 1 * GB, storage.CACHE_FLOOR_BYTES)).toBe(3 * GB - 1 * GB - storage.CACHE_FLOOR_BYTES);
  });
  const asked: number[] = [];
  await onDisk({ free: () => 3 * GB, total: 100 * GB, makeRoom: (wanted) => (asked.push(wanted), 7) }, async () => {
    expect(await storage.askForRoomAsync(4 * GB, 1_000_000)).toBe(7);
    expect(await storage.askForRoomAsync(4 * GB, 1_060_000)).toBe(0);
    expect(await storage.askForRoomAsync(4 * GB, 1_000_000 + 5 * 60_000)).toBe(7);
  });
  expect(asked).toEqual([4 * GB, 4 * GB]);
});

// Nov 21: an import too big for the disk had the cleaner give up the kept copies, and was refused all the same.
test("work that couldn't fit even with every copy the cleaner could take gone is refused without giving any up", () => {
  const { dir, cleanup } = fixtureHome("admit-hopeless");
  const real = storage.ledger.all();
  try {
    const disk = fs.statSync(dir).dev;
    storage.ledger.useRoots([{ dir, classify: () => ({ kind: "proxy", project: null, evictable: true }) }]);
    // 2 GB the cleaner could take on this disk.
    storage.ledger.replace([{ path: `${dir}/a.mp4`, bytes: 2 * GB, file: "1:1", disk, kind: "proxy", at: 0, project: null, evictable: true, owners: [] }]);
    const asked: number[] = [];
    onDisk({ free: () => 6 * GB, total: 128 * GB, makeRoom: (wanted) => (asked.push(wanted), 0) }, () => {
      // 40 GB: past the 6 GB free and the 2 GB that could go.
      expect(storage.admit(dir, 40 * GB, "This import")).not.toBeNull();
      expect(asked).toEqual([]);
      // 3 GB: it would fit once the cleaner made room, so it's asked.
      storage.admit(dir, 3 * GB, "This import");
      expect(asked.length).toBe(1);
    });
  } finally {
    storage.ledger.replace(real, 0);
    storage.ledger.useRoots([]);
    cleanup();
  }
});

test("work waiting for room gives up nothing while it fits or can't fit, and asks only for what's missing, every few minutes (JJ, Nov 22)", () => {
  const floor = storage.WORK_FLOOR_BYTES;
  let asked: number[] = [];
  onDisk({ free: () => 56 * GB, total: 494 * GB, makeRoom: (wanted) => (asked.push(wanted), 0) }, () => {
    expect(storage.roomToGoOn("/x", 3.5 * GB)).toBe(true);
  });
  expect(asked).toEqual([]);
  let free = floor;
  onDisk({ free: () => free, total: 494 * GB, makeRoom: (wanted) => (asked.push(wanted), (free = wanted), 0) }, () => {
    expect(storage.roomToGoOn("/x", GB, 10 * 60_000)).toBe(true);
    expect(asked).toEqual([GB + floor]);
    free = floor;
    expect(storage.roomToGoOn("/x", GB, 10 * 60_000 + 30_000)).toBe(false);
    expect(asked.length).toBe(1);
  });
  const { dir, cleanup } = fixtureHome("room-to-go-on");
  const real = storage.ledger.all();
  try {
    const disk = fs.statSync(dir).dev;
    storage.ledger.useRoots([{ dir, classify: () => ({ kind: "proxy", project: null, evictable: true }) }]);
    storage.ledger.replace([{ path: `${dir}/a.mp4`, bytes: 2 * GB, file: "1:1", disk, kind: "proxy", at: 0, project: null, evictable: true, owners: [] }]);
    asked = [];
    onDisk({ free: () => 56 * GB, total: 494 * GB, makeRoom: (wanted) => (asked.push(wanted), 0) }, () => {
      expect(storage.roomToGoOn(dir, 88.6 * GB)).toBe(false);
    });
    expect(asked).toEqual([]);
  } finally {
    storage.ledger.replace(real, 0);
    storage.ledger.useRoots([]);
    cleanup();
  }
});

test("work asked for evicts to keep what Edit keeps free, and is refused only past the writes' floor, in one line with the numbers", () => {
  // Room to spare: nothing asked of the cleaner.
  let asked: number[] = [];
  onDisk({ free: () => 100 * GB, total: 128 * GB, makeRoom: (wanted) => (asked.push(wanted), 0) }, () => {
    expect(storage.admit("/x", 5 * GB, "This import")).toBeNull();
  });
  expect(asked).toEqual([]);
  // 12 GB free for a 5 GB export: the cleaner is asked for 20 GB free (5 GB and the 15 GB kept), frees nothing, and
  // the export still goes ahead (as it did before the floor): only the writes' floor refuses.
  onDisk({ free: () => 12 * GB, total: 128 * GB, makeRoom: (wanted) => (asked.push(wanted), 0) }, () => {
    expect(storage.admit("/x", 5 * GB, "This export")).toBeNull();
  });
  expect(asked).toEqual([20 * GB]);
  // 6 GB free for 9 GB: the cleaner frees 2 GB of projects not in work, still short: refused with the numbers, once.
  asked = [];
  let free = 6 * GB;
  onDisk({ free: () => free, total: 128 * GB, makeRoom: (wanted) => (asked.push(wanted), (free += 2 * GB), 2 * GB) }, () => {
    const said = storage.admit("/x", 9 * GB, "This import", "import it again");
    expect(said).toBe(`This import needs about ${Math.round(9 + storage.WORK_FLOOR_BYTES / GB)} GB free and this ${process.platform === "darwin" ? "Mac" : "computer"} has 8.0 GB. Free some space, then import it again.`);
    // What every write under way still has to write counts against it.
    free = 30 * GB;
    const writing = storage.claim(22 * GB);
    expect(storage.admit("/x", 9 * GB, "This import")).not.toBeNull();
    writing.release();
    expect(storage.admit("/x", 9 * GB, "This import")).toBeNull();
  });
  expect(asked[0]).toBe(9 * GB + 15 * GB);
  // A disk whose free space can't be read refuses nothing.
  onDisk({ free: () => Number.POSITIVE_INFINITY, total: Number.NaN }, () => expect(storage.admit("/x", 1e15, "This import")).toBeNull());
});

test("the ledger: each file once by disk and by project, kept up as files are written and removed, and built off the thread as on it", async () => {
  const { store, cleanup } = fixtureHome("ledger");
  try {
    const home = store.home;
    const cache = store.cacheDir();
    const put = (path: string, bytes: number) => {
      fs.mkdirSync(path.slice(0, path.lastIndexOf("/")), { recursive: true });
      fs.writeFileSync(path, Buffer.alloc(bytes));
      return path;
    };
    const proxy = put(`${cache}/cloud/proxies/drive/AbcFile0001.mp4`, 1000);
    // The legacy preview of the same file under its media key: one file with two names.
    fs.mkdirSync(`${cache}/0123456789abcdef`, { recursive: true });
    fs.linkSync(proxy, `${cache}/0123456789abcdef/preview.mp4`);
    put(`${cache}/cloud/originals/drive/AbcFile0001/a.mp4`, 5000);
    put(`${cache}/export-chunks/p1-2/0123.mp4`, 300);
    put(`${cache}/export-chunks/p1-2/manifest-v1.json`, 10);
    put(`${cache}/export-chunks/p1-2_playback/0.mp4`, 30);
    put(`${cache}/playback/p1-2.mp4`, 700);
    put(`${cache}/cloud/exports/p1-2/effect-board-0123456789ab.mp4`, 70);
    put(`${cache}/cloud/pieces/v3/drive/AbcFile0001/native2/1.mp4`, 40);
    put(`${cache}/cleaned/p1-2-m1-0-1000.strip.mp4`, 90);
    put(`${home}/media/drive/AbcFile0001/a.mp4`, 5000);
    put(`${home}/media/p1-2/effect-renders/board.mp4`, 80);
    const roots = rootsOf(home, cache);
    const entries = walkSync(roots);
    // Off the thread, the same files.
    expect((await walk(roots)).map((one) => one.path).sort()).toEqual(entries.map((one) => one.path).sort());
    const ledger = new Ledger();
    ledger.useRoots(roots);
    ledger.replace(entries);
    const [disk] = [...ledger.disks().values()];
    // 1000 once (two names), 5000 + 5000, 300 + 10 + 30 + 700 + 70 + 40 + 90 + 80.
    expect(disk!.bytes).toBe(1000 + 10_000 + 1320);
    expect(disk!.kinds.proxy).toBe(1000);
    expect(disk!.kinds.original).toBe(10_000);
    expect(disk!.kinds.chunks).toBe(330);
    expect(disk!.kinds.derived).toBe(700);
    expect(disk!.kinds.effects).toBe(150);
    expect(disk!.kinds.pieces).toBe(40);
    expect(disk!.kinds.strips).toBe(90);
    // By project: what a folder names is that project's at once; the rest waits for the cleaner to say whose.
    const projects = ledger.projects();
    expect(projects.get("p1-2")!.bytes).toBe(300 + 30 + 700 + 70 + 80);
    // A file two projects use counts in each, once in each, and once on the disk.
    for (const entry of ledger.all()) if (entry.path === proxy || entry.path.endsWith("/preview.mp4")) entry.owners = ["p1-2", "p9-9"];
    expect(ledger.projects().get("p9-9")!.bytes).toBe(1000);
    expect(ledger.projects().get("p1-2")!.bytes).toBe(300 + 30 + 700 + 70 + 80 + 1000);
    expect([...ledger.disks().values()][0]!.bytes).toBe(1000 + 10_000 + 1320);
    // Removed: a file, then a folder and all under it.
    fs.rmSync(`${cache}/playback/p1-2.mp4`);
    ledger.forget(`${cache}/playback/p1-2.mp4`);
    ledger.forget(`${cache}/export-chunks`);
    expect([...ledger.disks().values()][0]!.bytes).toBe(1000 + 10_000 + 1320 - 700 - 340);
    expect(ledger.projects().get("p1-2")!.bytes).toBe(70 + 80 + 1000);
    // Written: counted at once, and again with its new size.
    const landed = put(`${cache}/cloud/proxies/drive/NewFile0001.mp4`, 400);
    ledger.note(landed);
    expect([...ledger.disks().values()][0]!.kinds.proxy).toBe(1400);
    fs.writeFileSync(landed, Buffer.alloc(600));
    ledger.note(landed);
    expect([...ledger.disks().values()][0]!.kinds.proxy).toBe(1600);
    // Outside its roots: not Edit's to count.
    ledger.note("/etc/hosts");
    expect(ledger.get("/etc/hosts")).toBeUndefined();
    expect(ledger.summary()).toContain("GB in");
  } finally {
    cleanup();
  }
});

test("what each file is: originals, proxies and derived copies are Edit's to take by state; paid strips, renders a project plays and a person's files never", () => {
  expect(classifyCache("cloud/originals/drive/x/a.mp4")).toEqual({ kind: "original", project: null, evictable: true });
  expect(classifyCache("cloud/blocks/0a1b/12")).toMatchObject({ kind: "proxy", evictable: true });
  expect(classifyCache("cloud/sound/originals/drive/x/a.mp4.mov")).toMatchObject({ kind: "derived", evictable: true });
  expect(classifyCache("cloud/excerpts/originals/drive/x/a.mp4/cells/0.mp4")).toMatchObject({ kind: "excerpts", evictable: true });
  expect(classifyCache("cloud/exports/p1-2/effect-board-0123.mp4")).toEqual({ kind: "effects", project: "p1-2", evictable: true });
  expect(classifyCache("cloud/exports/playback/p1-2/a.mp4")).toEqual({ kind: "derived", project: "p1-2", evictable: true });
  expect(classifyCache("cloud/tmp/up.mp4")).toMatchObject({ kind: "other", evictable: false });
  expect(classifyCache("export-chunks/p1-2/manifest-v1.json")).toMatchObject({ kind: "other", evictable: false });
  expect(classifyCache("export-chunks/p1-2/review/ab.mp4")).toEqual({ kind: "chunks", project: "p1-2", evictable: true });
  expect(classifyCache("export-chunks/p1-2_playback/0.mp4")).toEqual({ kind: "chunks", project: "p1-2", evictable: true });
  expect(classifyCache("playback/p1-2.mp4")).toEqual({ kind: "derived", project: "p1-2", evictable: true });
  expect(classifyCache("cleaned/x.strip.mp4")).toMatchObject({ kind: "strips", evictable: false });
  expect(classifyCache("0123456789abcdef/preview.mp4")).toMatchObject({ kind: "proxy", evictable: true });
  expect(classifyCache("0123456789abcdef/transcript.json")).toMatchObject({ kind: "other", evictable: false });
  expect(classifyMedia("drive/1AbCdEfGhIj/a.mp4")).toEqual({ kind: "original", project: null, evictable: true });
  expect(classifyMedia("p1-2/drive/1AbCdEfGhIj/a.mp4")).toEqual({ kind: "original", project: "p1-2", evictable: true });
  expect(classifyMedia("drive/youtube/jNQXAC9IVRw/zoo.mp4")).toMatchObject({ kind: "original", evictable: true });
  expect(classifyMedia("p1-2/effect-renders/board.mp4")).toEqual({ kind: "effects", project: "p1-2", evictable: false });
  expect(classifyMedia("p1-2/My cut.mp4")).toMatchObject({ evictable: false });
  expect(classifyMedia("p1-2/smooth/Shot.mp4")).toMatchObject({ evictable: false });
});

// Dec 4, an M1 Air at 12 GB free: a clean's last chunk done, its import waited for a whole cache pass it didn't need
// (queued behind the one running, 8 min 50 s in its chunk cache step alone), "100%" for 20 minutes until a restart.
test("a background import that fits above the floor goes on at once, the cleaner asked behind it and not again on the thread", async () => {
  const sync: number[] = [];
  let release: (() => void) | null = null;
  const gentle: number[] = [];
  await onDisk({ free: () => 12 * GB, total: 228 * GB, makeRoom: (wanted) => (sync.push(wanted), 0) }, async () => {
    // The pass for room never ends here: only a wait that doesn't need it can return.
    storage.diskHooks.makeRoomAsync = (wanted) => (gentle.push(wanted), new Promise<number>((resolve) => (release = () => resolve(0))));
    const went = await Promise.race([storage.roomFirst("/x", 0.3 * GB).then(() => "went"), Bun.sleep(200).then(() => "waited")]);
    expect(went).toBe("went");
    expect(gentle).toEqual([0.3 * GB + 15 * GB]);
    // The import's own check that follows lets it go without a pass of its own on the thread.
    expect(storage.admit("/x", 0.3 * GB, "This import")).toBeNull();
    expect(sync).toEqual([]);
    (release as (() => void) | null)?.();
  });
});

test("a background import that wouldn't fit above the floor waits for the cleaner's pass, which is what ends it", async () => {
  let free = storage.WORK_FLOOR_BYTES + 0.1 * GB;
  let ended = false;
  await onDisk({ free: () => free, total: 228 * GB }, async () => {
    storage.diskHooks.makeRoomAsync = async () => {
      await Bun.sleep(20);
      free += 20 * GB;
      return 20 * GB;
    };
    await storage.roomFirst("/x", 0.3 * GB).then(() => (ended = true));
    expect(ended).toBe(true);
    expect(free).toBeGreaterThan(20 * GB);
  });
});
