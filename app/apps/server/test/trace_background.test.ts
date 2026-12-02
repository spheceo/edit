// trace.ts adopted by the cache (Sphe, Dec 2: know exactly how long each stage takes): room asked of the cache is a
// wait of whatever asked, with the cleaner's pass a job under it.

import { afterEach, expect, test } from "bun:test";

import { makeRoomAsync } from "../src/cache_cleanup.ts";
import { join } from "../src/paths.ts";
import * as storage from "../src/storage.ts";
import * as trace from "../src/trace.ts";
import * as traceRead from "../src/trace_read.ts";
import { fixtureHome } from "./helpers/home.ts";

afterEach(() => {
  trace.resetForTests();
});

test("room asked of the cache is a wait of whatever asked, the cleaner's pass for it a job under that wait with what it freed", async () => {
  const { app, home, cleanup } = fixtureHome("trace-room");
  trace.openFile(home);
  const before = storage.diskHooks.makeRoomAsync;
  storage.diskHooks.makeRoomAsync = (wanted) => makeRoomAsync(app, wanted);
  try {
    const asker = trace.job("render", "effect render", { subject: "p1" });
    // More than the disk has: the pass runs and can't make it.
    const wanted = storage.freeBytes(app.store.cacheDir()) + 1e15;
    await trace.within(asker, () => storage.askForRoomAsync(wanted, Date.now() + 3_600_000));
    asker.end();
    await trace.flush();
    const line = traceRead.timeline(await traceRead.read(join(home, "logs")), asker.id)!;
    const wait = line.spans.find((one) => one.name === "room on the disk")!;
    expect(wait).toMatchObject({ wait: true, parent: asker.id, attrs: { wanted_bytes: wanted } });
    const pass = line.spans.find((one) => one.id === one.job && one.kind === "cache")!;
    expect(pass).toMatchObject({ name: "room for work", parent: wait.id, outcome: "ok", key: "cache:room" });
    expect(typeof pass.attrs?.freed_bytes).toBe("number");
    expect(line.spans.some((one) => one.job === pass.id && one.name === "the cache")).toBe(true);
  } finally {
    storage.diskHooks.makeRoomAsync = before;
    cleanup();
  }
});
