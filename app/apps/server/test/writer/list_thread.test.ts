// Home's list of scripts on a just-started Edit (Dec 1, #26: GET /api/writer/scripts held an 8 GB Mac's server for up
// to 15 s): the scripts not read since they changed are read one at a time, each file off the thread and a breath
// between, so nothing else in Edit waits on the whole of them. Here 40 scripts of ~2 MB each (~80 MB of JSON, as a
// team Mac has) are listed through the route while a timer beats every 20 ms. Read in one go, the longest gap between
// beats is the whole list (~0.8 s on mandalorian); a script at a time, it's a script's parse.

import { afterAll, expect, test } from "bun:test";
import * as fs from "node:fs";

import { respond } from "../../src/http/server.ts";
import { buildRouter } from "../../src/routes.ts";
import * as store from "../../src/writer/store.ts";
import { fixtureHome } from "../helpers/home.ts";

const fixture = fixtureHome("writer-list-thread");
afterAll(() => fixture.cleanup());

const COUNT = 40;
const WORDS = 25_000;

function written(index: number): void {
  const id = `7c2f0d3e-4b5e-4f60-8b9c-${String(index).padStart(12, "0")}`;
  const dir = store.scriptDir(store.dataDir(fixture.home), id);
  fs.mkdirSync(dir, { recursive: true });
  const words = Array.from({ length: WORDS }, (_, at) => ({ text: `word${at}`, start: at * 400, end: at * 400 + 350, speaker: "A", confidence: 0.98 }));
  const body = { id, title: `Case ${index}`, status: "ready", stage: "ready", revision: 1, updatedAt: index, durationMs: WORDS * 400, originalPath: "", sourceUrl: "", words, clips: [], overview: [], progress: 100, error: null, createdAt: 0, proxyPath: null };
  fs.writeFileSync(`${dir}/script.json`, JSON.stringify(body, null, 2));
}

test("Home's list of scripts reads them without keeping the server's thread for all of them", async () => {
  for (let index = 0; index < COUNT; index++) written(index);
  const router = buildRouter();
  let last = performance.now();
  let gap = 0;
  const beat = () => {
    const now = performance.now();
    gap = Math.max(gap, now - last);
    last = now;
  };
  const timer = setInterval(beat, 20);
  await Bun.sleep(40);
  last = performance.now();
  gap = 0;
  const started = performance.now();
  const response = (await respond(fixture.app, router, new Request("http://localhost:7700/api/writer/scripts", { headers: { host: "localhost:7700" } }), null))!;
  const took = performance.now() - started;
  beat();
  clearInterval(timer);
  expect(response.status).toBe(200);
  // Listed whole, and read once: the list after it only looks at the files' stamps.
  expect(store.list(store.dataDir(fixture.home)).length).toBe(COUNT);
  // Far under the whole list's time (the bar a slow CI Mac still passes, and one read in one go doesn't).
  expect(gap).toBeLessThan(Math.max(250, took / 3));
}, 60_000);
