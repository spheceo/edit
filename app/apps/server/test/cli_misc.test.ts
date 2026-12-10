// The cli-misc commands' formatting and small pure behavior (#140, #167, #177, #179, #183, #188).

import { expect, test } from "bun:test";

import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";

import { remoteDevicesTable } from "../src/cli.ts";
import { clipsTable, mediaTable, timeOf } from "../src/cli_clips.ts";
import { constantsIn, replaceConstant } from "../src/cli_effect.ts";
import { channelsTable } from "../src/cli_teaching.ts";
import { effectNames } from "../src/waits.ts";
import { commentsIn } from "../src/youtube_research.ts";
import { stamp } from "../src/diag.ts";
import { handlerFor, IN_APP } from "../src/mcp/registry.ts";
import "../src/agent_reports.ts";

test("edit remote devices prints a newest-first table and collapses duplicate registrations", () => {
  const now = Date.now();
  const text = remoteDevicesTable([
    { deviceId: "old123456789", label: "Studio Mac", build: "nightly-100", updatedAt: now - 86_400_000, enabled: true },
    { deviceId: "new123456789", label: "Studio Mac", build: "nightly-110", updatedAt: now - 60_000, enabled: true },
    { deviceId: "other1234567", label: "Office", build: "nightly-109", updatedAt: now - 120_000, enabled: true },
  ]);
  expect(text).toContain("new123");
  expect(text).toContain("other12");
  expect(text).not.toContain("old123");
  expect(text.indexOf("Studio Mac")).toBeLessThan(text.indexOf("Office"));
  expect(remoteDevicesTable([])).toBe("No devices yet");
});

test("edit channels lists channels active first with handle, group and state", () => {
  const text = channelsTable([
    { key: "ch-b", title: "Zed", handle: null, group: null, archived: true },
    { key: "ch-a", title: "Alpha", handle: "alpha", group: "Main", archived: false },
  ] as never);
  expect(text).toContain("ch-a");
  expect(text).toContain("@alpha");
  expect(text).toContain("put away");
  expect(text.indexOf("Alpha")).toBeLessThan(text.indexOf("Zed"));
});

test("clip times take seconds, clock times and frames; wait lines count long effect lists", () => {
  expect(timeOf("12.5", 30)).toBe(12.5);
  expect(timeOf("1:02.5", 30)).toBe(62.5);
  expect(timeOf("300f", 30)).toBe(10);
  expect(effectNames(["a", "b", "c", "d", "e"])).toBe("a, b, c, d, e");
  expect(effectNames(["a", "b", "c", "d", "e", "f"])).toBe("a, b, c and 3 more (6 effects)");
});

test("clip and media tables carry timeline and source times together", () => {
  const clips = clipsTable([
    {
      id: "c1",
      type: "video",
      track: "v1",
      start_frame: 30,
      end_frame: 90,
      start_s: 1,
      end_s: 3,
      duration_s: 2,
      media: "m1",
      media_name: "interview.mp4",
      source_in_s: 10,
      source_out_s: 14,
      speed: 2,
      scale: 1.25,
    },
  ] as never, 200);
  expect(clips).toContain("1–3s (30–90f)");
  expect(clips).toContain("10–14s");
  const media = mediaTable([
    { id: "m1", name: "interview.mp4", kind: "video", duration_s: 100, path: "/tmp/interview.mp4", used_source_ranges_s: [[10, 14]], scale: [1.25], speed: [2], clips: 1 },
  ], 200);
  expect(media).toContain("10–14");
  expect(media).toContain("/tmp/interview.mp4");
});

test("effect constants are found and replaced without touching code values", () => {
  const code = 'const TITLE = "Old";\nconst SIZE = 13;\nconst made = makeThing();\nwindow.seek = () => {};';
  expect(constantsIn(code).get("title")?.value).toBe("Old");
  expect(constantsIn(code).has("made")).toBe(false);
  const replaced = replaceConstant(code, "title", JSON.stringify("New"));
  expect(replaced).toContain('const TITLE = "New";');
  expect(replaced).toContain("const SIZE = 13;");
  expect(replaceConstant(code, "missing", "1")).toBeNull();
});

test("read_render_log reads this machine's render lines by project name or effect", async () => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "edit-render-log-"));
  try {
    fs.mkdirSync(path.join(home, "logs"), { recursive: true });
    fs.writeFileSync(path.join(home, "logs", "edit.log"), `${stamp(Date.now())} ERROR [effects] Case Video: lower-third's render failed: the font is missing\n${stamp(Date.now())} INFO [agent] unrelated\n`);
    const app = { store: { home, get: () => ({ project: { name: "Case Video" } }) } } as never;
    const tool = handlerFor("read_render_log");
    expect(tool).toBeDefined();
    const answer = await tool!.handler({ app, args: {}, projectId: "p1", scope: "p1", caller: IN_APP });
    expect(answer[0]?.type).toBe("text");
    expect((answer[0] as { text: string }).text).toContain("lower-third's render failed");
    expect((answer[0] as { text: string }).text).not.toContain("unrelated");
    const none = await tool!.handler({ app, args: { effect: "other" }, projectId: "p1", scope: "p1", caller: IN_APP });
    expect((none[0] as { text: string }).text).toContain("no render log lines");
  } finally {
    fs.rmSync(home, { recursive: true, force: true });
  }
});

test("YouTube source comments are kept short and shaped for Writer's source reading", () => {
  expect(commentsIn({ comments: [{ author: "viewer", text: "the moment is at 12:04", like_count: 42, timestamp: 123, extra: "dropped" }] })).toEqual([{ author: "viewer", text: "the moment is at 12:04", likes: 42, at: 123 }]);
  expect(commentsIn({})).toEqual([]);
});
