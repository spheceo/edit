// An export only the cloud still holds is brought back by a command (#165: a listed 5.1 GB export was gone from the
// Mac, and nothing fetched its cloud copy).

import { afterAll, beforeAll, expect, test } from "bun:test";
import * as fs from "node:fs";
import { join } from "node:path";

import * as cloud from "../src/cloud.ts";
import { fetchExport } from "../src/reviews.ts";
import { fixtureHome } from "./helpers/home.ts";
import { MockServer } from "./mocks/server.ts";

let mock: MockServer;
let restore: () => void;

beforeAll(() => {
  mock = MockServer.start();
  restore = mock.useEnv({ EDIT_RELAY_TOKEN: "cloud-token" });
  cloud.timing.sleep = async () => {};
});

afterAll(() => {
  restore();
  mock.stop();
});

test("the newest export gone from here is downloaded back to where it was made; with none, it says so", async () => {
  const fixture = fixtureHome("export-fetch");
  try {
    const id = fixture.store.create("Gone", { width: 1920, height: 1080, fps: 30 }).project.id;
    await expect(fetchExport(fixture.app, id)).rejects.toThrow("none is kept in the cloud");
    const folder = join(fixture.dir, "Exports");
    fs.mkdirSync(folder, { recursive: true });
    const bytes = new Uint8Array(4096).map((_, n) => n % 251);
    mock.cloud.put(`edit/exports/${id}/Gone.mp4`, bytes);
    const record = (path: string, finished: number, key?: string) => ({ path, name: "Gone", finished_ms: finished, seconds: 10, bytes: bytes.length, frames: 300, whole: true, format: "mp4", ...(key === undefined ? {} : { cloudKey: key }) });
    fs.writeFileSync(join(fixture.home, "exports.json"), JSON.stringify({ [id]: [record(join(folder, "Old.mp4"), 1), record(join(folder, "Gone.mp4"), 2, `edit/exports/${id}/Gone.mp4`)] }));
    const done = await fetchExport(fixture.app, id);
    expect(done).toEqual({ path: join(folder, "Gone.mp4"), bytes: bytes.length });
    expect(Buffer.from(fs.readFileSync(done.path)).equals(Buffer.from(bytes))).toBe(true);
    // Here now: nothing more to bring back.
    await expect(fetchExport(fixture.app, id)).rejects.toThrow("on this computer already");
  } finally {
    fixture.cleanup();
  }
});
