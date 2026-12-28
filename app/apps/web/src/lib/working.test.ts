// A live turn's "Working for _" (agentTurns.ts): when it shows, and how it reads.

import { expect, test } from "vitest";

import { scriptEntries } from "../script/chat/editor-entries";
import type { AgentEntry } from "./agent";
import type { Project } from "./types";
import { groupKind, stepKind } from "./steps";
import { agentSpot, buildTurns, callTitle, conversationEntries, groupSummary, hqActivity, isWorking, shortSpan, shownText, thinkingWord } from "./agentTurns";

test("unknown tool names cannot resolve to inherited methods in chat", () => {
  for (const name of ["toString", "constructor", "__proto__"]) {
    const call: AgentEntry = { id: name, kind: "tool", tool: name, text: "", status: "running" };
    expect(stepKind(name)).toBe("other");
    expect(groupKind([call])).toBe("other");
    expect(hqActivity([call])).toBe("Working");
    expect(groupSummary([call])).toBe("Ran a step");
    expect(typeof callTitle(call)).toBe("string");
  }
});

test("file reads and image reads from the same provider stay distinct", () => {
  const read = (file_path: string): AgentEntry => ({
    id: file_path, kind: "tool", tool: "Read", text: "", detail: JSON.stringify({ file_path }),
  });
  const calls = [read("code/main.rs"), read("code/main.rs"), read("frame.AVIF"), read("cut.png")];
  expect(groupSummary(calls)).toBe("Read a file and looked at 2 pictures");
  expect(callTitle(calls[0]!)).toBe("Read code/main.rs");
  expect(callTitle(calls[2]!)).toBe("Looked at a picture");
});

test("a turn is working once it calls a tool or a few seconds in", () => {
  expect(isWorking(1200, false)).toBe(false);
  expect(isWorking(1200, true)).toBe(true);
  expect(isWorking(5000, false)).toBe(true);
});

test("a picture's placeholder text is not shown; its words are", () => {
  expect(shownText("[Image: image.png; ref=image_c0a2255e-e6ec-4af2-9baf-0b98ead27093]")).toBe("");
  expect(shownText("Use this one [Image: a.jpg; ref=x]\n\nand make it pop")).toBe("Use this one\n\nand make it pop");
  expect(shownText("An [Image] is worth a thousand words")).toBe("An [Image] is worth a thousand words");
});

test("a live thumbnail turn shows reasoning between the words and the tool still running", () => {
  const entries: AgentEntry[] = [
    { id: "u", kind: "user", text: "Lighten him", at: 1 },
    { id: "think", kind: "thinking", text: "The officer is still too dark.", status: "done", at: 2 },
    { id: "said", kind: "assistant", text: "I'm still on it.", at: 3 },
    { id: "tool", kind: "tool", tool: "make_picture", text: "Lighten him", status: "running", at: 4 },
    { id: "again", kind: "thinking", text: "", status: "running", at: 5 },
  ];
  const turn = buildTurns(entries, true)[0]!;
  expect(turn.live).toBe(true);
  expect(turn.parts.map((part) => part.kind)).toEqual(["thinking", "entry", "group", "thinking"]);
  const running = turn.parts.find((part) => part.kind === "group");
  expect(running?.kind === "group" && running.calls[0]?.status).toBe("running");
  expect(callTitle({ id: "tool", kind: "tool", tool: "make_picture", text: "", status: "running" })).toBe("Making a picture on OpenArt");
  expect(callTitle({ id: "tool", kind: "tool", tool: "Read", text: "", status: "done" })).toBe("Looked at a picture");
  expect(groupSummary([
    { id: "a", kind: "tool", tool: "Read", text: "" },
    { id: "b", kind: "tool", tool: "Read", text: "" },
    { id: "c", kind: "tool", tool: "Read", text: "" },
    { id: "d", kind: "tool", tool: "make_picture", text: "" },
  ])).toBe("Looked at 3 pictures and made a picture");
});

test("Edit V2's steps say what they did, a group by its kinds", () => {
  // Sphe, Nov 12: "Ran 1 command and changed 1 file", not "Ran 7 steps" and look_at_media seven times.
  const step = (tool: string, args: object) => ({ id: tool, kind: "tool", tool, text: "", status: "done", detail: JSON.stringify(args) }) as const;
  expect(callTitle(step("look_at_media", { media_id: "m1892", start: 18, end: 38, count: 24 }))).toBe("Studied the reference 18–38s");
  expect(callTitle(step("look_at_effect", { name: "paper-board-2", times: [5.6] }))).toBe("Looked at paper-board-2 at 5.6s");
  expect(callTitle(step("effect_settings", { name: "date" }))).toBe("Checked settings for date");
  expect(callTitle(step("effect_settings", { name: "date", values: { date: "May 6" } }))).toBe("Updated settings for date");
  expect(callTitle(step("Read", { file_path: "/x/effects/paper-board/scene.html", offset: 47 }))).toBe("Read paper-board/scene.html");
  expect(callTitle(step("Read", { file_path: "/x/frame.png" }))).toBe("Looked at a picture");
  expect(callTitle(step("look_at_found", {}))).toBe("Look at found");
  expect(groupSummary([
    step("Edit", { file_path: "/a/scene.html" }),
    step("Edit", { file_path: "/a/scene.html" }),
    step("look_at_effect", { name: "b" }),
    step("look_at_effect", { name: "b" }),
  ])).toBe("Edited a file and looked at the graphic 2 times");
  expect(groupSummary([step("Bash", { command: "ls" }), step("Write", { file_path: "/a/b.ts" })])).toBe("Ran a command and edited a file");
  expect(groupSummary([step("read_skill", {}), step("look_at_media", {}), step("look_at_media", {}), step("wait", {}), step("Edit", { file_path: "/a" }), step("Edit", { file_path: "/a" }), step("Edit", { file_path: "/a" })])).toBe("Studied the reference 2 times, edited a file and 2 more steps");
});

test("a compaction's line folds away with the turn's work", () => {
  const turn = buildTurns([
    { id: "u", kind: "user", text: "go", at: 0 },
    { id: "c", kind: "compact", text: "", status: "done", at: 1 },
    { id: "a", kind: "assistant", text: "Done.", at: 2 },
  ], false)[0]!;
  expect(turn.answer.map((entry) => entry.id)).toEqual(["a"]);
  expect(turn.work.map((part) => (part.kind === "entry" ? part.entry.id : part.kind))).toEqual(["c"]);
});

test("while Claude Code compacts, the viewer's indicator says so", () => {
  const now = 10_000;
  const entries = [
    { id: "u", kind: "user", text: "go", at: 0 },
    { id: "t", kind: "tool", tool: "look_at_effect", text: "", status: "done", at: 1000 },
    { id: "c", kind: "compact", text: "", status: "running", at: 2000 },
  ] as const;
  expect(hqActivity([...entries], now)).toBe("Compacting context");
  expect(hqActivity([...entries.slice(0, 2), { ...entries[2], status: "done" }], now)).not.toBe("Compacting context");
});

test("between its steps Claude's word moves on every few seconds, not the same Thinking", () => {
  const first = thinkingWord(0, 0);
  expect(thinkingWord(0, 3000)).toBe(first);
  expect(thinkingWord(0, 3600)).not.toBe(first);
  expect(new Set(Array.from({ length: 30 }, (_, step) => thinkingWord(0, step * 3500))).size).toBeGreaterThan(10);
  expect(shortSpan(72_000)).toBe("1m 12s");
});

test("Edit V2's stage words follow what its agent is doing", () => {
  const user = { id: "u", kind: "user" as const, text: "make a board", at: 1_000 };
  const tool = (name: string, status: "running" | "done") => ({ id: name, kind: "tool" as const, text: "", tool: name, status });
  expect(hqActivity([user, tool("import_link", "running")], 2_000)).toBe("Bringing the video in");
  expect(hqActivity([user, tool("import_link", "done"), tool("look_at_media", "running")], 2_000)).toBe("Studying the reference");
  expect(hqActivity([user, tool("Write", "running")], 2_000)).toBe("Writing the graphic");
  expect(hqActivity([user, tool("look_at_effect", "running")], 2_000)).toBe("Looking at what it made");
  expect(hqActivity([user, tool("add_effect", "running")], 2_000)).toBe("Placing it");
  expect(hqActivity([user, tool("something_new", "running")], 2_000)).toBe("Working");
  // Between steps it's thinking: one of the thinking words, as the chat says it.
  expect(hqActivity([user, tool("Write", "done")], 2_000)).toBe(thinkingWord(1_000, 1_000));
});

test("Edit V2's agent is placed on the bar where its newest call of the turn names a place", () => {
  // Sphe, Nov 13: a dot where the agent is editing, in place of the pill over the picture.
  const project = {
    settings: { width: 1920, height: 1080, fps: 30 },
    media: [{ id: "m1", effect: "map-route-9" }],
    clips: [{ id: "c1", type: "video", media: "m1", start: 900 }, { id: "c2", type: "video", media: "m2", start: 3000 }],
  } as unknown as Project;
  const tool = (id: string, name: string, input: Record<string, unknown>, status: AgentEntry["status"] = "done"): AgentEntry => ({ id, kind: "tool", tool: name, text: "", detail: JSON.stringify(input), status });
  const user: AgentEntry = { id: "u", kind: "user", text: "make the map", at: 1 };
  // No turn running, or none of it named a place: no dot.
  expect(agentSpot([user, tool("a", "render_frame", { time: 10 })], project, false)).toBeNull();
  expect(agentSpot([user, tool("a", "get_edit_context", {})], project, true)).toBeNull();
  // A time, a clip, an effect by name, an effect's code by its file.
  expect(agentSpot([user, tool("a", "render_frame", { time: 10 })], project, true)?.frame).toBe(300);
  expect(agentSpot([user, tool("a", "update_clip", { clip_id: "c2", patch: { speed: 2 } })], project, true)?.frame).toBe(3000);
  expect(agentSpot([user, tool("a", "look_at_effect", { name: "map-route-9", start: 2 })], project, true)?.frame).toBe(960);
  const writing = agentSpot([user, tool("a", "render_frame", { time: 10 }), tool("b", "Write", { file_path: "/home/x/.edit/media/p1/effects/map-route-9/scene.html" }, "running")], project, true);
  expect(writing).toEqual({ frame: 900, what: "Writing the graphic · map-route-9" });
  // An earlier turn's calls don't count.
  expect(agentSpot([tool("a", "render_frame", { time: 10 }), user], project, true)).toBeNull();
});

test("every workspace names a web action while it runs and when it finishes without arguments", () => {
  const call = { name: "search_web", state: "running" as const };
  const team = conversationEntries([], 0, { startedAt: 1, tools: [call] }, () => []);
  const script = scriptEntries([], { text: "", trace: [{ at: 0, calls: [{ id: "tool", tool: call.name, state: call.state, label: "" }] }] });
  for (const entry of [team[0]!, script[0]!, { id: "edit", kind: "tool" as const, tool: "search_web", status: "running" as const, text: "" }]) {
    expect(callTitle(entry)).toBe("Searching the web");
  }
  const done = { ...team[0]!, status: "done" as const };
  expect(callTitle(done)).toBe("Searched the web");
  expect(callTitle({ ...done, detail: JSON.stringify({ query: "B-roll" }) })).toBe("Searched “B-roll”");
  expect(callTitle({ ...done, tool: "read_page", detail: "Not JSON" })).toBe("Read a page");
  expect(callTitle({ ...done, tool: "search_youtube", detail: "null" })).toBe("Searched YouTube");
  expect(callTitle({ ...done, tool: "read_page", detail: '{"url":"https://www.example.org/1"}' })).toBe("Read example.org");
});

test("an interrupted tool in a saved chat no longer shimmers as though it is still running", () => {
  const [script] = scriptEntries([{ role: "editor", text: "Interrupted", failed: true, at: 25,
    trace: [{ at: 0, calls: [{ id: "c1", tool: "find_words", label: "", state: "running" }] }] }]);
  const [team] = conversationEntries([{ role: "claude", text: "", at: 25,
    tools: [{ name: "search_web", state: "running" }] }], 0, null, () => []);
  expect(script?.status).toBe("stopped");
  expect(team?.status).toBe("stopped");
});

test("live team and script traces keep stable ids, reasoning and individual tool results in order", () => {
  const thinking = { kind: "thinking", text: "Checking", active: true } as const;
  const text = { kind: "text", text: "Here it is" } as const;
  const calls = [
    { id: "a", state: "error" as const, name: "read_page", detail: "offline" },
    { id: "b", state: "done" as const, name: "search_web" },
  ];
  const team = conversationEntries([], 0, {
    startedAt: 42,
    said: "duplicate",
    tools: calls,
    trace: [thinking, { kind: "tools", calls }, text],
  }, () => []);
  const script = scriptEntries([], {
    text: "duplicate",
    parts: [thinking, { kind: "tools", calls: calls.map(({ name, ...call }) => ({ ...call, tool: name, label: "" })) }, text],
  }, null, 42);
  expect(team.map((entry) => entry.id)).toEqual(["live-42-think-0", "live-a", "live-b", "live-42-text-2"]);
  expect(script.map((entry) => entry.id)).toEqual(["live-think-0", "live-tool-a", "live-tool-b", "live-text-2"]);
  for (const entries of [team, script]) {
    expect(entries.map((entry) => entry.status)).toEqual(["running", "failed", "done", undefined]);
    expect(entries.map((entry) => entry.kind)).toEqual(["thinking", "tool", "tool", "assistant"]);
    expect(entries[1]).toMatchObject({ detail: "offline", at: 42 });
    expect(entries.at(-1)?.text).toBe("Here it is");
  }
});

test("the web action aliases and Kanban details agree across chats", () => {
  const call = (tool: string, status: AgentEntry["status"], detail?: string) =>
    callTitle({ id: "tool", kind: "tool", tool, status, text: "", detail });
  expect(call("WebSearch", "running")).toBe("Searching the web");
  expect(call("WebFetch", "done", "{}")).toBe("Read a page");
  expect(call("change_card", "running")).toBe("Changing the card on Kanban");
  expect(call("change_card", "done", '{"move_to":"Ready"}')).toBe("Moved the card to Ready");
  expect(call("add_card", "done")).toBe("Added a card to Kanban");
});
