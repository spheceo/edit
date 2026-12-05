// A drive that stops answering leaves Edit's thread alone (#74): kenobi's
// exports were on a USB drive that hung, and the archive carried on at every
// start froze Edit within a second, deleting a file there.

import { afterEach, expect, spyOn, test } from "bun:test";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";

import * as drives from "../src/drives.ts";
import { archiveExportFile, archiveFinished, archiveJob, dropArchived, dropKept, exportCloud, listExports, type ExportRecord } from "../src/exports.ts";
import * as jobs from "../src/jobs.ts";

const spies: { mockRestore(): void }[] = [];
afterEach(() => {
  for (const spy of spies.splice(0)) spy.mockRestore();
  drives.lookWith(null);
  drives.probe.ms = 3000;
});

/** A drive whose every look hangs, as kenobi's did: how many looks were started. */
function hung(): { looks: number } {
  const seen = { looks: 0 };
  drives.lookWith(() => {
    seen.looks += 1;
    return new Promise(() => {});
  });
  drives.probe.ms = 50;
  return seen;
}

test("which paths are on an external drive", () => {
  expect(drives.driveOf("/Volumes/External/Edit/Out.mp4")).toBe("/Volumes/External");
  expect(drives.driveOf("/media/sphe/USB/a.mp4")).toBe("/media/sphe/USB");
  expect(drives.driveOf("/run/media/sphe/USB/a.mp4")).toBe("/run/media/sphe/USB");
  expect(drives.driveOf("/mnt/disk/a.mp4")).toBe("/mnt/disk");
  expect(drives.driveOf("/Users/jj/Movies/Edit/Out.mp4")).toBeNull();
  expect(drives.driveOf("/tmp/x")).toBeNull();
  expect(drives.answering("/Users/jj/Movies/Edit/Out.mp4")).toBe(true);
});

test("a hung drive is not answering, is asked once at a time however often it's touched, and answers again when it does", async () => {
  const seen = hung();
  const file = "/Volumes/External/Edit/Out.mp4";
  // Not known yet: not touched, and asked in the background.
  expect(drives.answering(file)).toBe(false);
  expect(await drives.settled(file)).toBe(false);
  for (let i = 0; i < 5; i += 1) {
    expect(await drives.settled(file)).toBe(false);
    expect(drives.answering(file)).toBe(false);
  }
  // Its first look never came back: no second one started (each would keep a thread of the disk pool).
  expect(seen.looks).toBe(1);
  // Plugged back in: it answers.
  drives.lookWith(async () => ({}));
  expect(await drives.settled(file)).toBe(true);
  expect(drives.answering(file)).toBe(true);
});

test("an archive carried on at start whose drive hangs waits instead of freezing Edit, and nothing there is touched", async () => {
  hung();
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "edit-drives-"));
  try {
    const output = "/Volumes/External/Edit/Case.mp4";
    const key = "edit/exports/p1/Case.mp4";
    const record: ExportRecord = { path: output, name: "Case.mp4", finished_ms: 1, seconds: 1, bytes: 50, frames: 30, whole: true, format: "h264", cloudKey: key };
    fs.writeFileSync(path.join(home, "exports.json"), JSON.stringify({ p1: [record] }));
    const job = jobs.begin(home, "archive", "p1", { output, key, record }, output, "uploading");
    // Any look at the file would be the hang: none is made.
    const looked: string[] = [];
    for (const name of ["existsSync", "statSync", "rmSync", "statfsSync"] as const) {
      const real = fs[name] as (...args: unknown[]) => unknown;
      spies.push(spyOn(fs, name).mockImplementation(((...args: unknown[]) => {
        if (String(args[0]).startsWith("/Volumes/External")) looked.push(`${name} ${String(args[0])}`);
        return real(...args);
      }) as never));
    }
    spies.push(spyOn(exportCloud, "head").mockImplementation(async () => ({ size: 50 })));
    await archiveJob(home, job, () => archiveFinished(home, "p1", output, key, record));
    expect(jobs.get(home, job)?.state).toBe("waiting");
    // The cleaners pass it by too, and the list doesn't call it missing.
    expect(dropKept(home, path.join(home, "Other.mp4"), () => 0)).toBe(0);
    expect(dropArchived(home, home, Number.MAX_SAFE_INTEGER, () => 0)).toBe(0);
    expect(listExports(home, "p1")).toEqual([expect.objectContaining({ path: output, missing: false })]);
    expect(looked).toEqual([]);
  } finally {
    fs.rmSync(home, { recursive: true, force: true });
  }
});

test("a drive that answers a look but hangs a delete never holds the thread: the delete is given its time, the drive is left alone until it comes back, and no second one is sent (#74 on nightly-118)", async () => {
  // kenobi's remounted drive: a stat of its root answered, `unlink` hung.
  drives.lookWith(async () => ({}));
  let unlinks = 0;
  let back: (() => void) | null = null;
  drives.removeWith(() => {
    unlinks += 1;
    return new Promise<void>((resolve) => {
      back = resolve;
    });
  });
  drives.removal.ms = 50;
  try {
    const file = "/Volumes/External/Edit/Out.mp4";
    expect(await drives.settled(file)).toBe(true);
    // The thread runs on while the delete hangs: a timer set now fires before the delete is given up on.
    let ticked = false;
    setTimeout(() => (ticked = true), 0);
    expect(await drives.remove(file)).toBe(false);
    expect(ticked).toBe(true);
    // Taken as not answering, whatever a look at its root says, and nothing more is sent to it.
    expect(drives.answering(file)).toBe(false);
    expect(await drives.settled(file)).toBe(false);
    expect(await drives.remove("/Volumes/External/Edit/Other.mp4")).toBe(false);
    expect(unlinks).toBe(1);
    // The delete comes back at last: the drive answers again, and deletes go.
    back!();
    await Bun.sleep(0);
    expect(await drives.settled(file)).toBe(true);
    drives.removeWith(async () => undefined);
    expect(await drives.remove(file)).toBe(true);
  } finally {
    drives.removeWith(null);
    drives.removal.ms = 10_000;
  }
});

test("an export in the cloud already whose drive hangs its delete is let go of off the thread: the archive ends, Edit answers meanwhile (#74 on nightly-118)", async () => {
  drives.lookWith(async () => ({}));
  drives.removeWith(() => new Promise(() => {}));
  drives.removal.ms = 50;
  const output = "/Volumes/External/Edit/Case.mp4";
  const real = fs.statSync;
  spies.push(spyOn(fs, "statSync").mockImplementation(((...args: Parameters<typeof fs.statSync>) => (String(args[0]) === output ? { size: 50 } : real(...args))) as never));
  const synchronous: string[] = [];
  for (const name of ["rmSync", "unlinkSync"] as const) {
    const own = fs[name] as (...args: unknown[]) => unknown;
    spies.push(spyOn(fs, name).mockImplementation(((...args: unknown[]) => {
      if (String(args[0]).startsWith("/Volumes/External")) synchronous.push(`${name} ${String(args[0])}`);
      return own(...args);
    }) as never));
  }
  try {
    const io = { ...exportCloud, head: async () => ({ size: 50 }), upload: async () => undefined } as typeof exportCloud;
    await drives.settled(output);
    // Up already (carried on after a restart), the disk short: its local copy is let go of, and that delete hangs.
    expect(await archiveExportFile(output, "edit/exports/p1/Case.mp4", io, () => 0, undefined, true)).toBe(false);
    expect(synchronous).toEqual([]);
    expect(drives.answering(output)).toBe(false);
  } finally {
    drives.removeWith(null);
    drives.removal.ms = 10_000;
  }
});
