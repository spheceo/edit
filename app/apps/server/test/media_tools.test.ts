import { afterEach, expect, test } from "bun:test";

import type { App } from "../src/app.ts";
import { dispatch } from "../src/mcp/index.ts";
import { registerMediaTools } from "../src/media_tools.ts";
import { fixtureHome, type Fixture } from "./helpers/home.ts";
import { media } from "./helpers/model.ts";

registerMediaTools();

let fixture: Fixture | null = null;
afterEach(() => {
  fixture?.cleanup();
  fixture = null;
});

async function setUp(name: string): Promise<{ app: App; id: string }> {
  fixture = fixtureHome(name);
  const id = fixture.store.create("tools", { width: 1920, height: 1080, fps: 30 }).project.id;
  fixture.store.setActive(id);
  await fixture.store.update(id, "test", (project) => {
    project.media.push(media({ id: "m1", name: "bodycam.mp4", path: "/tmp/bodycam.mp4", kind: "video", duration: 20, width: 1920, height: 1080, fps: 30 }));
  });
  return { app: fixture.app, id };
}

async function call(app: App, name: string, args: Record<string, unknown>) {
  const reply = (await dispatch(app, { id: 1, method: "tools/call", params: { name, arguments: args } }, null)) as {
    result: { content: { type: string; text?: string }[]; isError: boolean };
  };
  return reply.result;
}

test("media_masks stores source boxes normalized on the media and replaces the list", async () => {
  const { app, id } = await setUp("media-masks");
  const made = await call(app, "media_masks", {
    media_id: "m1",
    masks: [{ x: 960, y: 540, width: 480, height: 270, radius: 42, feather: 12, purpose: "logo", from: 2, to: 8 }],
  });
  expect(made.isError, made.content[0]?.text).toBe(false);
  const stored = app.store.get(id)!.project.media[0]!.masks?.[0];
  expect(stored).toMatchObject({ x: 0.5, y: 0.5, width: 0.25, height: 0.25, radius: 42, feather: 12, shape: "rect", style: "gaussian", purpose: "logo", from: 2, to: 8 });
  expect(made.content[0]?.text).toContain("m1 has 1 source mask");

  const cleared = await call(app, "media_masks", { media_id: "m1", masks: [] });
  expect(cleared.isError).toBe(false);
  expect(app.store.get(id)!.project.media[0]!.masks).toEqual([]);
});

test("media_masks refuses boxes outside the source", async () => {
  const { app } = await setUp("media-masks-bad");
  const bad = await call(app, "media_masks", { media_id: "m1", masks: [{ x: 1800, y: 0, width: 200, height: 100 }] });
  expect(bad.isError).toBe(true);
  expect(bad.content[0]?.text).toContain("inside its 1920x1080");
});
