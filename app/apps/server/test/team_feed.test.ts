// The team's feed on the server (src/team_feed.ts): a burst of notices is one read of its topic, after DEBOUNCE_MS and
// no sooner than GAP_MS after the topic's last, told to the pages too; without a live feed every poll keeps its rate.

import { afterEach, expect, test } from "bun:test";

import type { App } from "../src/app.ts";
import * as teamFeed from "../src/team_feed.ts";

afterEach(() => teamFeed.resetForTests());

function fakeApp() {
  const emitted: Record<string, unknown>[] = [];
  const app = { store: { home: "/nowhere", emit: (event: Record<string, unknown>) => emitted.push(event) } } as unknown as App;
  return { app, emitted };
}

test("a burst of notices is one read of its topic, told to the pages, and other topics aren't read", async () => {
  const { app, emitted } = fakeApp();
  teamFeed.start(app);
  let later = 0;
  let reviews = 0;
  teamFeed.on("later", () => void later++);
  teamFeed.on("reviews", () => void reviews++);
  teamFeed.hearForTests(["later"]);
  teamFeed.hearForTests(["later", "ideas"]);
  expect(later).toBe(0);
  await Bun.sleep(teamFeed.DEBOUNCE_MS + 100);
  expect(later).toBe(1);
  expect(reviews).toBe(0);
  expect(emitted).toContainEqual({ type: "team", topics: ["later"] });
  expect(emitted).toContainEqual({ type: "team", topics: ["ideas"] });
  // Anything may have changed (the line came back): every topic once.
  teamFeed.hearForTests(null);
  await Bun.sleep(teamFeed.GAP_MS.later + 200);
  expect(later).toBe(2);
  expect(reviews).toBe(1);
});

test("projects are read at most every GAP_MS however often they change", async () => {
  const { app } = fakeApp();
  teamFeed.start(app);
  let reads = 0;
  teamFeed.on("projects", () => void reads++);
  teamFeed.hearForTests(["projects"]);
  await Bun.sleep(teamFeed.DEBOUNCE_MS + 100);
  expect(reads).toBe(1);
  teamFeed.hearForTests(["projects"]);
  await Bun.sleep(teamFeed.DEBOUNCE_MS + 100);
  // The next waits out the gap.
  expect(reads).toBe(1);
});

test("without a live feed (signed out, a relay without it) every poll keeps its old rate", () => {
  const { app } = fakeApp();
  teamFeed.start(app);
  expect(teamFeed.live()).toBe(false);
  expect(teamFeed.every("reviews", 120_000)).toBe(120_000);
  expect(teamFeed.due("reviews", 120_000, Date.now() - 119_500)).toBe(true);
  expect(teamFeed.due("reviews", 120_000, Date.now() - 60_000)).toBe(false);
});
