// `edit jobs`' rows as /api/host/jobs enriches them: a share waiting on its graphics says how many and how long.

import { expect, spyOn, test } from "bun:test";

import * as effects from "../src/effects.ts";
import { respond } from "../src/http/server.ts";
import * as jobs from "../src/jobs.ts";
import * as reviews from "../src/reviews.ts";
import { buildRouter } from "../src/routes.ts";
import { fixtureHome } from "./helpers/home.ts";

test("edit jobs: a share waiting for its graphics says their count and time left", async () => {
  const fixture = fixtureHome("host-jobs-graphics");
  const id = fixture.store.create("Cops", { width: 1920, height: 1080, fps: 30 }).project.id;
  const key = jobs.begin(fixture.home, "share", id, {});
  jobs.settle(fixture.home, key, "waiting", { step: reviews.GRAPHICS_WAIT, error: "the court effect is still rendering" });
  const wait = spyOn(effects, "graphicsWait").mockReturnValue({
    graphics: [
      { name: "court", state: "rendering", drawn: 40, frames: 100, fps: 10, why: null },
      { name: "map", state: "queued", drawn: 0, frames: 50, fps: 10, why: "waiting behind the court effect's render" },
    ],
    eta_s: 11,
  } as never);
  try {
    const response = (await respond(fixture.app, buildRouter(), new Request(`http://localhost:7700/api/host/jobs`, { headers: { host: "localhost:7700" } }), null))!;
    const body = (await response.json()) as { jobs: Record<string, unknown>[] };
    const row = body.jobs.find((one) => one.key === key)!;
    expect(row.state).toBe("waiting");
    expect(row.step).toBe("waiting on 2 graphics: court rendering 40/100 at 10 fps; map queued 0/50 at 10 fps (waiting behind the court effect's render) · about 11 s left");
    expect(row.eta_s).toBe(11);
  } finally {
    wait.mockRestore();
    fixture.cleanup();
  }
});
