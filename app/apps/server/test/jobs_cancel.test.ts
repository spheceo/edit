// Every key `edit jobs` lists cancels by that key (#46: a removal listed as running answered "no job"), through the
// same Stop the app's waiting row uses, saying what it kept and what it didn't.

import { expect, test } from "bun:test";

import * as background from "../src/background.ts";
import { respond } from "../src/http/server.ts";
import * as jobs from "../src/jobs.ts";
import { stopSaid, type PieceRow } from "../src/removal_schedule.ts";
import { buildRouter } from "../src/routes.ts";
import { fixtureHome } from "./helpers/home.ts";

test("a removal's Stop says the cleaned pieces it kept and the ones it left as they were", () => {
  const row = (state: string): PieceRow => ({ key: `k${Math.random()}`, what: "watermark", media: "m", name: "tape", from: 0, to: 8, state });
  const rows = [...Array.from({ length: 92 }, () => row("done")), ...Array.from({ length: 14 }, () => row("queued")), row("running"), row("failed"), row("none")];
  expect(stopSaid(rows)).toEqual({ kept: "92 cleaned pieces kept", dropped: "15 pieces not done and 1 piece that failed left as they were" });
  expect(stopSaid([row("done"), row("queued")])).toEqual({ kept: "1 cleaned piece kept", dropped: "1 piece not done left as it was" });
  expect(stopSaid([])).toEqual({});
});

test("edit jobs cancel stops work listed beside the table by its key, through the app's Stop, and says what it kept; a key not listed is no job", async () => {
  const fixture = fixtureHome("jobs-cancel");
  const router = buildRouter();
  const call = async (method: string, path: string, body?: unknown) => {
    const response = (await respond(fixture.app, router, new Request(`http://localhost:7700${path}`, { method, headers: { host: "localhost:7700", "content-type": "application/json" }, ...(body === undefined ? {} : { body: JSON.stringify(body) }) }), null))!;
    return { status: response.status, body: (await response.json()) as Record<string, unknown> };
  };
  const id = fixture.store.create("Cops", { width: 1920, height: 1080, fps: 30 }).project.id;
  const running = new Set([id]);
  const stopped: string[] = [];
  background.provide("cleaning", {
    line: (_app, project) => (running.has(project) ? { label: "Cleaning", done: 3, total: 5, started_at: 1 } : null),
    stop: (_app, project) => {
      running.delete(project);
      stopped.push(project);
      return { kept: "3 cleaned pieces kept", dropped: "2 pieces not done left as they were" };
    },
    underWay: (project) => running.has(project),
  });
  const unshow = jobs.show(() => [...running].map((project) => ({ key: `cleaning:${project}`, kind: "cleaning", project, state: "running" as const, step: "3 of 5 pieces", updated_ms: 1 })));
  try {
    expect((await call("GET", "/api/host/jobs")).body.jobs).toContainEqual(expect.objectContaining({ key: `cleaning:${id}`, state: "running" }));
    const done = await call("POST", "/api/host/jobs/cancel", { key: `cleaning:${id}` });
    expect(done).toEqual({ status: 200, body: { cancelled: `cleaning:${id}`, kept: "3 cleaned pieces kept", dropped: "2 pieces not done left as they were" } });
    expect(stopped).toEqual([id]);
    // Gone from the list: cancelling it again is no job.
    const again = await call("POST", "/api/host/jobs/cancel", { key: `cleaning:${id}` });
    expect(again.status).toBe(400);
    expect(String(again.body.error)).toContain(`no job cleaning:${id}`);
    // The app's Stop is the same path, and says the same.
    running.add(id);
    const app = await call("POST", `/api/projects/${id}/background/cleaning/stop`);
    expect(app.body).toEqual({ lines: [], said: { kept: "3 cleaned pieces kept", dropped: "2 pieces not done left as they were" } });
  } finally {
    unshow();
    fixture.cleanup();
  }
});
