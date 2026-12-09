// A first build held when the import is ready (a channel taught nothing, given no note: scripting.ts
// `needsTeaching`) keeps why on the script (`buildWaits`), for the phone's script page to say with a "Write it"; one
// with a note builds and keeps nothing.

import { afterAll, afterEach, beforeAll, expect, test } from "bun:test";

import type { Script } from "@edit/types/writer";

import * as agentLibrary from "../../src/agent_library.ts";
import * as imports from "../../src/writer/imports.ts";
import * as scripting from "../../src/writer/scripting.ts";
import * as store from "../../src/writer/store.ts";
import { fixtureHome } from "../helpers/home.ts";
import { MockServer } from "../mocks/server.ts";

let mock: MockServer;
let restore: () => void;
const built: [string, string][] = [];
const hooksBuild = imports.hooks.build;

beforeAll(() => {
  mock = MockServer.start();
  restore = mock.useEnv({ EDIT_RELAY_TOKEN: "cloud-token" });
  imports.hooks.build = (_app, id, note) => void built.push([id, note]);
});

afterAll(() => {
  imports.hooks.build = hooksBuild;
  restore();
  mock.stop();
});

afterEach(() => {
  agentLibrary.useSkillsForTests([]);
  built.length = 0;
});

function ready(data: string, id: string, note: string): Script {
  const script: Script = { id, title: "Case", sourceKind: "youtube", sourceUrl: "", originalPath: "", status: "ready", stage: "ready", progress: 100, error: null, durationMs: 4_000, words: [], clips: [{ id: "c1", startMs: 0, endMs: 4_000 }], overview: [], revision: 1, createdAt: 0, updatedAt: 0, proxyPath: null, channel: "ch-untaught", firstBuild: { note } };
  store.write(store.scriptDir(data, id), script);
  return script;
}

async function settled(data: string, id: string): Promise<Script> {
  for (let tries = 0; tries < 100; tries++) {
    const now = store.read(store.scriptDir(data, id));
    if (now.firstBuild === undefined) return now;
    await Bun.sleep(5);
  }
  throw new Error("the first build was never taken up");
}

test("a first build held for a channel taught nothing says why on the script; one with a note builds and says nothing", async () => {
  const fixture = fixtureHome("build-waits");
  const data = store.dataDir(fixture.home);
  agentLibrary.useSkillsForTests([]);

  imports.buildIfWaiting(fixture.app, data, ready(data, "b0000001", ""));
  const held = await settled(data, "b0000001");
  expect(held.buildWaits).toBe(scripting.UNTAUGHT);
  expect(built).toEqual([]);

  imports.buildIfWaiting(fixture.app, data, ready(data, "b0000002", "Write the script."));
  const started = await settled(data, "b0000002");
  expect(started.buildWaits).toBeUndefined();
  expect(built).toEqual([["b0000002", "Write the script."]]);
  fixture.cleanup();
});
