// #89 (Dec 4): a cloud project never opened here answered every read with "No project" (`edit sheet`, the agent's
// get_edit_context and read_skill), nothing but the web page brought it here, and `edit sheet` waited out its ten
// minutes on footage still coming down. Now a tool call naming one brings it here (never its lock), `edit take` does
// it from a shell with its footage and says who's editing it, and a look at footage not here says so within a bound.

import { afterAll, beforeAll, expect, test } from "bun:test";

import * as accounts from "../src/accounts.ts";
import { takenText } from "../src/cli_hold.ts";
import * as cloud from "../src/cloud.ts";
import { Cloud } from "../src/cloud_projects.ts";
import { footageAway, lookAt, lookTiming, registerEditingTools } from "../src/edit_tools.ts";
import { respond } from "../src/http/server.ts";
import { call } from "../src/mcp/index.ts";
import type { Media, Project } from "../src/model.ts";
import { newProject } from "../src/project.ts";
import { buildRouter } from "../src/routes.ts";
import { fixtureHome } from "./helpers/home.ts";
import { clip } from "./helpers/model.ts";
import { MockServer } from "./mocks/server.ts";

let mock: MockServer;
let restore: () => void;

beforeAll(() => {
  registerEditingTools();
  mock = MockServer.start();
  restore = mock.useEnv({ EDIT_RELAY_TOKEN: "cloud-token", EDIT_CLOUD_HOLDER: undefined });
  cloud.timing.sleep = async () => {};
});

afterAll(() => {
  accounts.resetForTests();
  restore();
  mock.stop();
});

const SIZE = { width: 1920, height: 1080, fps: 30 };

async function ask(app: ReturnType<typeof fixtureHome>["app"], method: string, path: string) {
  const response = (await respond(app, buildRouter(), new Request(`http://localhost:7700${path}`, { method, headers: { host: "localhost:7700" } }), null))!;
  return { status: response.status, body: (await response.json()) as Record<string, unknown> };
}

test("a tool call naming a cloud project not here brings it here, its lock left with whoever has it; edit take says who", async () => {
  const fixture = fixtureHome("cloud-take", { machine: "this-mac" });
  new Cloud(fixture.home, "this-mac").attach(fixture.store);
  try {
    accounts.signedInForTests(["edit.bodycam"]);
    // zegcy, edited on kenobi and never opened here.
    const id = "p1796389727581-8121";
    mock.cloud.convex.saveElsewhere(newProject(id, "zegcy", SIZE) as unknown as Record<string, unknown>, "kenobi");
    mock.cloud.convex.lockFor(id, "kenobi");
    expect(fixture.store.get(id)).toBeNull();
    const read = await call(fixture.app, "get_project", { project_id: id }, null);
    expect(JSON.stringify(read)).toContain("zegcy");
    expect(fixture.store.get(id)).not.toBeNull();
    expect(mock.cloud.convex.locks.get(id)?.holder).toBe("kenobi");
    // From a shell: it's here now, and kenobi is editing it.
    const taken = await ask(fixture.app, "POST", `/api/projects/${id}/cloud/take`);
    expect(taken.body).toEqual({ brought: false, cloud: true, holder: "kenobi" });
    expect(takenText({ name: "zegcy", shortId: "zegcy" }, taken.body as never)).toBe("zegcy (zegcy) was here already\nkenobi is editing it: what's changed here waits until they let go (Take over in Edit's window takes it from them)");
    // Another, nobody editing it: brought by edit take itself.
    const other = "p1796389727581-9000";
    mock.cloud.convex.saveElsewhere(newProject(other, "czs45", SIZE) as unknown as Record<string, unknown>, "kenobi");
    expect((await ask(fixture.app, "POST", `/api/projects/${other}/cloud/take`)).body).toEqual({ brought: true, cloud: true, holder: null });
    expect(fixture.store.get(other)).not.toBeNull();
    // An id the cloud doesn't have either: the plain "no project", never a cloud failure.
    await expect(call(fixture.app, "get_project", { project_id: "p1796389727581-1" }, null)).rejects.toThrow("no project p1796389727581-1");
  } finally {
    accounts.resetForTests();
    fixture.cleanup();
  }
});

test("a look at footage not on this machine says so within its bound; footage here is drawn as it comes", async () => {
  const media: Media = { id: "m8", name: "Bodycam 8.mp4", path: "/nowhere/bodycam-8.mp4", kind: "video", duration: 60, width: 1920, height: 1080, fps: 30, has_audio: true } as Media;
  const project: Project = { ...newProject("p1-8", "zegcy", SIZE), media: [media] };
  project.clips.push(clip({ id: "c1", type: "video", track: "v1", media: "m8", start: 0, duration: 30, source_in: 0 }));
  expect(footageAway("/tmp/no-cache", project, [10]).map((one) => one.id)).toEqual(["m8"]);
  // Past its clip, nothing of it is looked at.
  expect(footageAway("/tmp/no-cache", project, [5000])).toEqual([]);
  const saved = lookTiming.awayMs;
  lookTiming.awayMs = 30;
  try {
    await expect(lookAt("/tmp/no-cache", project, [10], () => new Promise(() => {}))).rejects.toThrow(
      "the footage there (“Bodycam 8.mp4”) isn't on this machine yet, and reading it from the cloud took over 0 s: edit footage pull",
    );
    // Drawn within the bound: its answer.
    expect(await lookAt("/tmp/no-cache", project, [10], async () => "drawn")).toBe("drawn");
    expect(await lookAt("/tmp/no-cache", project, [5000], () => new Promise((resolve) => setTimeout(() => resolve("late but here"), 60)))).toBe("late but here");
  } finally {
    lookTiming.awayMs = saved;
  }
});
