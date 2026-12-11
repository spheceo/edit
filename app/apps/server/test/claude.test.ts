// The agent on Claude Code: its models read into the panel's, and a turn's
// messages (shaped as a real Opus 5.5 turn sent them) mapped onto the chat,
// with a stand-in query (no Claude Code is started).

import { EDIT_EVENT } from "../src/edit_event.ts";
import { expect, spyOn, test } from "bun:test";

import * as fs from "node:fs";
import { join } from "node:path";

import * as jobs from "../src/jobs.ts";
import * as localPreviews from "../src/local_previews.ts";

import { agentHooks, agentInstructions, Agents, editToolsFailed, readChat, recapOf, STALL_MS, stuckConversation, timing, TURN_LOST, type Queued } from "../src/agent.ts";
import * as claude from "../src/claude.ts";
import * as modelChoice from "../src/model_choice.ts";
import * as planLimit from "../src/plan_limit.ts";
import * as projectPause from "../src/project_pause.ts";
import * as notices from "../src/notices.ts";
import * as toolChanges from "../src/tool_changes.ts";
import { fixtureHome } from "./helpers/home.ts";
import { media } from "./helpers/model.ts";

const MODELS = [
  { value: "default", displayName: "Default (recommended)", description: "" },
  { value: "opus", resolvedModel: "claude-opus-5-5", displayName: "Opus 5.5", description: "Most capable", supportsEffort: true, supportedEffortLevels: ["low", "medium", "high", "xhigh", "max"] },
  { value: "haiku", displayName: "Haiku 5.5", description: "Fastest", supportsEffort: false },
] as claude.ModelInfo[];

test("opus is the default at medium and claude code's own default row is left out", () => {
  const models = claude.catalog(MODELS);
  expect(models.map((model) => model.id)).toEqual(["opus", "haiku"]);
  expect(models[0]).toMatchObject({ is_default: true, default_effort: "medium", efforts: ["low", "medium", "high", "xhigh", "max"] });
  expect(models[1]).toMatchObject({ is_default: false, efforts: [] });
});

test("plans and results read as the user sees them", () => {
  expect(claude.planName("max")).toBe("Claude Max");
  expect(claude.planName("Claude Pro")).toBe("Claude Pro");
  expect(claude.resultError({ subtype: "success", is_error: false })).toBeNull();
  expect(claude.resultError({ subtype: "error_during_execution", errors: ["API Error: 529 overloaded"] })).toBe("API Error: 529 overloaded");
  expect(claude.toolName("mcp__edit__get_edit_context")).toBe("get_edit_context");
});

/** A stand-in query: the test pushes messages; interrupt ends it as stopped (or never answers, `hangs`). */
function fakeQuery(hangs = false) {
  const queue: unknown[] = [];
  let wake: (() => void) | null = null;
  let ended = false;
  let interrupted = false;
  let closed = false;
  const push = (message: unknown) => {
    queue.push(message);
    wake?.();
  };
  const end = () => {
    ended = true;
    wake?.();
  };
  async function* messages() {
    for (;;) {
      while (queue.length > 0) yield queue.shift();
      if (ended) return;
      await new Promise<void>((resolve) => {
        wake = resolve;
      });
      wake = null;
    }
  }
  const generator = messages();
  const query = Object.assign(generator, {
    interrupt: async () => {
      interrupted = true;
      if (hangs) return new Promise<undefined>(() => {});
      push({ type: "result", subtype: "error_during_execution", errors: ["interrupted"], usage: {} });
      end();
      return undefined;
    },
    close: () => {
      closed = true;
      end();
    },
  });
  return { query: query as unknown as claude.Query, push, end, interrupted: () => interrupted, closed: () => closed };
}

async function settle(): Promise<void> {
  for (let i = 0; i < 10; i++) await Bun.sleep(0);
}

/** Waits until `asked` holds `count` sends (a follow-up lands a second after a turn ends), within 10 s: on a loaded CI runner the second can run long. */
async function askedCount(asked: unknown[], count: number): Promise<void> {
  const until = Date.now() + 10_000;
  while (asked.length < count && Date.now() < until) await Bun.sleep(25);
  await settle();
}

function agentsWith(home: ReturnType<typeof fixtureHome>, hangs = false) {
  const agents = new Agents(home.store, home.home, 7700);
  const asked: { prompt: string | AsyncIterable<claude.UserMessage>; options: claude.Options }[] = [];
  const queries: ReturnType<typeof fakeQuery>[] = [];
  agents.findClaude = async () => "/test/claude";
  agents.listClaudeModels = async () => MODELS;
  agents.claudeQuery = async (params) => {
    asked.push(params);
    const fake = fakeQuery(hangs);
    queries.push(fake);
    return fake.query;
  };
  return { agents, asked, queries };
}

const stream = (event: Record<string, unknown>) => ({ type: "stream_event", event, parent_tool_use_id: null });

test("an edit project's turn runs in its effects folder with the file tools, allowed there and nowhere else", async () => {
  const home = fixtureHome("claude-hq");
  try {
    const project = home.store.create("HQ test", { width: 1920, height: 1080, fps: 30 }).project.id;
    const { agents, asked, queries } = agentsWith(home);
    await agents.send(project, "Make the evidence board", null, null);
    const { options } = asked[0]!;
    const folder = fs.realpathSync(join(home.home, "media", project, "effects"));
    expect(options.cwd).toBe(folder);
    expect(options.tools).toEqual(["Read", "Write", "Edit", "Glob", "Grep", "ToolSearch"]);
    expect(options.allowedTools).toEqual(["mcp__edit", "ToolSearch", `Read(/${folder}/**)`, `Edit(/${folder}/**)`, `Write(/${folder}/**)`]);
    // Still nothing asked and nothing run: a tool that isn't allowed is refused.
    expect(options.permissionMode).toBe("dontAsk");
    // Compacts at Claude Code's 400k window (not 1M) and defers non-core MCP schemas behind ToolSearch.
    expect(options.env?.CLAUDE_CODE_AUTO_COMPACT_WINDOW).toBe("400000");
    expect(options.env?.ENABLE_TOOL_SEARCH).toBe("true");
    expect(String(options.systemPrompt)).toContain("VIDEO EDITING");
    expect(String(options.systemPrompt)).toContain("ToolSearch");
    // Opus 5.5 thinking high until the person picks in it, whatever another project's on (Sphe, Nov 16; Fable 5.2 until then).
    expect(options.model).toBe("claude-opus-5-5");
    expect(options.effort).toBe("high");
    expect(agents.modelName(project)).toBe("Opus 5.5");
    // Static + channel prefix precedes project-specific details so parallel agents share prompt cache.
    const secondPrompt = agentInstructions({ ...home.store.get(project)!.project, name: "Another video" });
    const firstPrompt = String(options.systemPrompt);
    const sharedPrefix = firstPrompt.slice(0, firstPrompt.indexOf("THIS PROJECT:"));
    expect(sharedPrefix.length).toBeGreaterThan(2000);
    expect(secondPrompt.startsWith(sharedPrefix)).toBe(true);
    queries[0]!.push({ type: "system", subtype: "init", session_id: "session-hq" });
    queries[0]!.push({ type: "result", subtype: "success", is_error: false, usage: {} });
    queries[0]!.end();
    await settle();

    // Its own pick in the menu, at any time (Sphe, Nov 11): the next turn is on it, the other chats' pick untouched.
    modelChoice.pickFor(project, "claude-sonnet-5-5");
    modelChoice.save({ ...modelChoice.current(), edit_effort: "medium" });
    expect(JSON.parse(fs.readFileSync(`${home.home}/models.json`, "utf8"))).toEqual({ revision: "claude-opus-5-5", effort: "medium", edit_effort: "medium", projects: { [project]: "claude-sonnet-5-5" } });
    expect(agents.modelName(project)).toBe("Sonnet 5.5");
    await agents.send(project, "Make it red", null, null);
    expect(asked[1]!.options.model).toBe("claude-sonnet-5-5");
    expect(asked[1]!.options.effort).toBe("medium");
    expect(asked[1]!.options.resume).toBe("session-hq");
    // The other chats' pick changed: edit_effort stays.
    modelChoice.save({ ...modelChoice.current(), effort: "low" });
    expect(modelChoice.current()).toMatchObject({ edit_effort: "medium", projects: { [project]: "claude-sonnet-5-5" } });
    // A new project opens on Opus 5.5, though the last pick was Sonnet's (Sphe, Nov 16).
    const next = home.store.create("HQ next", { width: 1920, height: 1080, fps: 30 }).project.id;
    expect(agents.modelName(next)).toBe("Opus 5.5");
    expect(agents.turnModel(next)).toBe("claude-opus-5-5");
    // Unassigned edits use their own model and the edit effort too.
    const other = home.store.create("Not HQ", { width: 1920, height: 1080, fps: 30 }).project.id;
    expect(agents.modelName(other)).toBe("Opus 5.5");
    await agents.send(other, "Tighten the intro", null, null);
    expect(asked[2]!.options.model).toBe("claude-opus-5-5");
    expect(asked[2]!.options.effort).toBe("medium");
  } finally {
    modelChoice.save({});
    home.cleanup();
  }
});


test("a person-cancelled job is remembered only until the project's next turn starts", () => {
  const key = jobs.keyOf("clean", "p1");
  jobs.notePersonCancel(key);
  expect(jobs.personCancelled(key)).toBe(true);
  jobs.clearPersonCancels("p1");
  expect(jobs.personCancelled(key)).toBe(false);
});


test("pause interrupts without losing the queue, and resume carries on in the same conversation", async () => {
  const { home, project, agents, asked, queries } = claudeProject("claude-pause");
  try {
    await agents.send(project, "Make it tighter", null, null);
    await agents.pause(project);
    await settle();
    const paused = agents.withChat(project);
    expect(paused.running).toBe(false);
    expect(queries[0]!.interrupted()).toBe(true);
    expect(paused.entries.some((entry) => entry.text === "Stopped.")).toBe(false);

    await agents.message(project, "Also fix the ending", null, null, "", [], null);
    expect(agents.withChat(project).queue.map((one) => one.text)).toEqual(["Also fix the ending"]);
    expect(asked).toHaveLength(1);

    // Kept in the home too: a restart doesn't resume what a person paused (#134).
    expect(JSON.parse(fs.readFileSync(join(home.home, "paused.json"), "utf8"))).toEqual([project]);
    projectPause.reset();
    projectPause.load(home.home);
    expect(projectPause.paused(project)).toBe(true);

    await agents.resume(project);
    expect(JSON.parse(fs.readFileSync(join(home.home, "paused.json"), "utf8"))).toEqual([]);
    expect(asked).toHaveLength(2);
    expect(String(asked[1]!.prompt)).toContain("You were paused while working on this request: Make it tighter");
    expect(String(asked[1]!.prompt)).toContain("Carry on from where you stopped");
  } finally {
    projectPause.reset();
    home.cleanup();
  }
});

/** A project with the agent on Claude Code, for one test. */
async function hqProject(name: string) {
  return claudeProject(name);
}

/** A stand-in query's turn ending as it should. */
function ends(query: ReturnType<typeof fakeQuery>): void {
  query.push({ type: "result", subtype: "success", is_error: false, usage: {} });
  query.end();
}

test("a message sent while an Edit V2 turn runs waits on the server, kept with the chat, and goes as the next turn when it ends; cancel takes one out", async () => {
  const { home, project, agents, asked, queries } = await hqProject("claude-hq-queue");
  const read = agentHooks.messageContext;
  // What's at its playhead is read as it goes.
  agentHooks.messageContext = async (_project, playhead) => `\n\n(the playhead at ${playhead})`;
  try {
    await agents.send(project, "Make the evidence board", null, null);
    queries[0]!.push({ type: "system", subtype: "init", session_id: "session-1" });
    await settle();
    const first = await agents.message(project, "Make it red", null, null, "(read now)", [{ name: "ref.png", kind: "image", media: "m1" }], 120, "s1");
    const second = await agents.message(project, "And add a stamp", null, null, "", [], null);
    const third = await agents.message(project, "Never mind", null, null, "", [], null);
    expect([first?.text, second?.text, third?.text]).toEqual(["Make it red", "And add a stamp", "Never mind"]);
    // Queued, not sent.
    expect(asked.length).toBe(1);
    expect(agents.withChat(project).entries.filter((item) => item.kind === "user").map((item) => item.text)).toEqual(["Make the evidence board"]);
    expect(agents.cancelQueued(project, third!.id)).toBe(true);
    expect(agents.cancelQueued(project, third!.id)).toBe(false);
    expect((agents.chat(project) as { queue: { text: string }[] }).queue.map((one) => one.text)).toEqual(["Make it red", "And add a stamp"]);
    // Kept in the chat's file, read back as it was (a restart, another editor).
    const saved = readChat(fs.readFileSync(home.store.chatPath(project), "utf8"));
    expect(saved.queue).toEqual([
      { id: first!.id, text: "Make it red", at: first!.at, playhead: 120, attachments: [{ name: "ref.png", kind: "image", media: "m1" }], sendId: "s1" },
      { id: second!.id, text: "And add a stamp", at: second!.at, playhead: null },
    ]);

    // The turn ends: the first goes by itself, in the same conversation, its playhead read now; the second waits.
    ends(queries[0]!);
    await askedCount(asked, 2);
    expect(asked[1]!.options.resume).toBe("session-1");
    expect(String(asked[1]!.prompt)).toContain("Make it red");
    expect(agents.withChat(project).entries.filter((item) => item.kind === "user").at(-1)).toMatchObject({ text: "Make it red", attachments: [{ name: "ref.png", kind: "image", media: "m1" }], sendId: "s1" });
    // Its page's id goes with it into the chat, so a send of it repeated is told as the same message (media_tools.ts).
    expect((agents.chat(project) as { entries: { send_id?: string }[] }).entries.filter((item) => item.send_id !== undefined).map((item) => item.send_id)).toEqual(["s1"]);
    expect(readChat(fs.readFileSync(home.store.chatPath(project), "utf8")).entries.find((item) => item.sendId === "s1")?.text).toBe("Make it red");
    expect(agents.withChat(project).queue.map((one) => one.text)).toEqual(["And add a stamp"]);
    expect(agents.withChat(project).running).toBe(true);

    // A turn that ends with an error doesn't send the queue on: it waits, shown.
    queries[1]!.push({ type: "result", subtype: "error_during_execution", errors: ["The tool broke the page"], usage: {} });
    queries[1]!.end();
    await settle();
    await Bun.sleep(50);
    expect(agents.withChat(project).running).toBe(false);
    expect(asked.length).toBe(2);
    expect(agents.withChat(project).queue.map((one) => one.text)).toEqual(["And add a stamp"]);

    // A message sent with nothing running starts its turn as ever; the queue goes on after it.
    await agents.send(project, "Carry on", null, null);
    expect(asked[2]!.prompt).toBe("Carry on");
    // Stopped by the person: the queue goes with the turn it was meant for (#143).
    const dropped = await agents.stop(project);
    await settle();
    await Bun.sleep(50);
    expect(agents.withChat(project).running).toBe(false);
    expect(asked.length).toBe(3);
    expect(dropped).toBe(1);
    expect(agents.withChat(project).queue).toEqual([]);
  } finally {
    agentHooks.messageContext = read;
    agents.shutdown();
    home.cleanup();
  }
});

test("steer stops the running turn and sends the queued message in its place, in the same conversation, the rest left queued", async () => {
  const { home, project, agents, asked, queries } = await hqProject("claude-hq-steer");
  try {
    await agents.send(project, "Make the evidence board", null, null);
    queries[0]!.push({ type: "system", subtype: "init", session_id: "session-1" });
    await settle();
    const wait = await agents.message(project, "Then a lower third", null, null, "", [], null);
    const now = await agents.message(project, "Make the board blue instead", null, null, "", [], null);
    await agents.steer(project, now!.id);
    expect(queries[0]!.interrupted()).toBe(true);
    expect(asked.length).toBe(2);
    expect(asked[1]!.prompt).toBe("Make the board blue instead");
    expect(asked[1]!.options.resume).toBe("session-1");
    const chat = agents.withChat(project);
    expect(chat.running).toBe(true);
    // The stop isn't said: the steered message follows it.
    expect(chat.entries.some((item) => item.kind === "error")).toBe(false);
    expect(chat.queue.map((one) => one.id)).toEqual([wait!.id]);
    // The steered turn ends: the rest of the queue goes on.
    ends(queries[1]!);
    await askedCount(asked, 3);
    expect(asked[2]!.prompt).toBe("Then a lower third");
    expect(agents.withChat(project).queue).toEqual([]);
    // With nothing running a message isn't queued: it starts its turn.
    ends(queries[2]!);
    await settle();
    expect(agents.withChat(project).running).toBe(false);
    const idle = await agents.message(project, "One more", null, null, "", [], null);
    expect(idle).toBeNull();
    expect(asked[3]!.prompt).toBe("One more");
  } finally {
    agents.shutdown();
    home.cleanup();
  }
});

test("a queue left when Edit quit goes on after the turn a restart carries on", async () => {
  const { home, project, agents, queries } = await hqProject("claude-hq-restart");
  try {
    await agents.send(project, "Make the evidence board", null, null);
    queries[0]!.push({ type: "system", subtype: "init", session_id: "session-1" });
    await settle();
    await agents.message(project, "Make it red", null, null, "", [], null);
    agents.shutdown();
    await settle();
    // Quitting doesn't send it.
    expect(agents.withChat(project).queue.map((one) => one.text)).toEqual(["Make it red"]);
    const after = agentsWith(home);
    expect(after.agents.withChat(project).queue.map((one) => one.text)).toEqual(["Make it red"]);
    await after.agents.resumeInterrupted();
    await settle();
    expect(after.asked[0]!.prompt).toStartWith("(Edit, automatically) Edit restarted");
    ends(after.queries[0]!);
    await askedCount(after.asked, 2);
    expect(after.asked[1]!.prompt).toBe("Make it red");
    expect(after.asked[1]!.options.resume).toBe("session-1");
    after.agents.shutdown();
  } finally {
    home.cleanup();
  }
});

test("claude is the default provider and a turn streams text and edit tools onto the chat", async () => {
  const home = fixtureHome("claude");
  try {
    const project = home.store.create("Claude test", { width: 1920, height: 1080, fps: 30 }).project.id;
    const { agents, asked, queries } = agentsWith(home);

    await agents.send(project, "Tighten the intro", null, null);
    const { prompt, options } = asked[0]!;
    expect(prompt).toBe("Tighten the intro");
    expect(options.model).toBe("claude-opus-5-5");
    expect(options.effort).toBe("high");
    expect(options.tools).toEqual(["Read", "Write", "Edit", "Glob", "Grep", "ToolSearch"]);
    expect(options.allowedTools).toContain("mcp__edit");
    expect(options.allowedTools).toContain("ToolSearch");
    expect(options.permissionMode).toBe("dontAsk");
    expect(options.settingSources).toEqual([]);
    expect(options.strictMcpConfig).toBe(true);
    expect(options.pathToClaudeCodeExecutable).toBe("/test/claude");
    expect(options.mcpServers).toEqual({ edit: { type: "http", url: `http://127.0.0.1:7700/mcp?project=${project}&by=edit`, alwaysLoad: true } });
    expect(options.resume).toBeUndefined();
    expect(options.env?.CLAUDE_CODE_AUTO_COMPACT_WINDOW).toBe("400000");
    expect(options.env?.ENABLE_TOOL_SEARCH).toBe("true");
    expect(String(options.systemPrompt)).toContain("ToolSearch");
    expect(String(options.systemPrompt)).not.toContain("yield_time_ms");

    const q = queries[0]!;
    q.push({ type: "system", subtype: "init", session_id: "session-1" });
    q.push(stream({ type: "message_start" }));
    q.push(stream({ type: "content_block_start", index: 0, content_block: { type: "text", text: "" } }));
    q.push(stream({ type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "Reading " } }));
    q.push(stream({ type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "the intro." } }));
    q.push(stream({ type: "content_block_stop", index: 0 }));
    q.push(stream({ type: "content_block_start", index: 1, content_block: { type: "tool_use", id: "toolu_1", name: "mcp__edit__get_edit_context", input: {} } }));
    q.push({ type: "assistant", parent_tool_use_id: null, message: { content: [{ type: "tool_use", id: "toolu_1", name: "mcp__edit__get_edit_context", input: { section: "intro" } }] } });
    q.push(stream({ type: "content_block_stop", index: 1 }));
    q.push({ type: "user", parent_tool_use_id: null, message: { content: [{ type: "tool_result", tool_use_id: "toolu_1", content: [{ type: "text", text: "{}" }] }] } });
    q.push(stream({ type: "message_start" }));
    q.push(stream({ type: "content_block_start", index: 0, content_block: { type: "thinking", thinking: "" } }));
    q.push(stream({ type: "content_block_stop", index: 0 }));
    q.push(stream({ type: "content_block_start", index: 1, content_block: { type: "text", text: "" } }));
    q.push(stream({ type: "content_block_delta", index: 1, delta: { type: "text_delta", text: "Cut 2 s at 00:04." } }));
    q.push(stream({ type: "content_block_stop", index: 1 }));
    await settle();

    let chat = agents.withChat(project);
    expect(chat.running).toBe(true);
    expect(chat.provider).toBe("claude");
    expect(chat.thread).toBe("session-1");
    expect(chat.entries.map((item) => [item.kind, item.text, item.tool ?? null, item.status ?? null])).toEqual([
      ["user", "Tighten the intro", null, null],
      ["assistant", "Reading the intro.", null, null],
      ["tool", "section: intro", "get_edit_context", "done"],
      ["assistant", "Cut 2 s at 00:04.", null, null],
    ]);

    q.push({ type: "result", subtype: "success", is_error: false, usage: { input_tokens: 4, cache_read_input_tokens: 100, output_tokens: 20 } });
    q.end();
    await settle();
    chat = agents.withChat(project);
    expect(chat.running).toBe(false);
    expect(chat.entries.some((item) => item.kind === "error")).toBe(false);

    // The next message resumes the same session.
    await agents.send(project, "And the outro", null, "high");
    expect(asked[1]!.options.resume).toBe("session-1");
    expect(asked[1]!.options.effort).toBe("high");
  } finally {
    home.cleanup();
  }
});

test("a compaction shows in the chat as it happens, then how much it took off", async () => {
  // Sphe, Nov 12: "show when there is compaction occurring, as it occurs ... then it shows how much was compacted".
  const home = fixtureHome("claude-compact");
  try {
    const project = home.store.create("Compact", { width: 1920, height: 1080, fps: 30 }).project.id;
    const { agents, queries } = agentsWith(home);
    await agents.send(project, "Carry on", null, null);
    const q = queries[0]!;
    q.push({ type: "system", subtype: "init", session_id: "session-1" });
    q.push({ type: "system", subtype: "status", status: "compacting" });
    await settle();
    const line = () => agents.withChat(project).entries.find((item) => item.kind === "compact");
    expect(line()?.status).toBe("running");
    // Its size after isn't said: the next call's reading is it.
    q.push({ type: "system", subtype: "compact_boundary", compact_metadata: { trigger: "auto", pre_tokens: 967_000 } });
    q.push({ type: "system", subtype: "status", status: null, compact_result: "success" });
    await settle();
    expect(line()?.status).toBe("done");
    expect(JSON.parse(line()!.detail!)).toEqual({ pre: 967_000, post: null });
    q.push(stream({ type: "message_start", message: { usage: { input_tokens: 700, cache_creation_input_tokens: 22_000, cache_read_input_tokens: 0 } } }));
    await settle();
    expect(JSON.parse(line()!.detail!)).toEqual({ pre: 967_000, post: 22_700 });
    expect(agents.withChat(project).entries.filter((item) => item.kind === "compact")).toHaveLength(1);
    q.push({ type: "result", subtype: "success", is_error: false, usage: {} });
    q.end();
    await settle();
  } finally {
    home.cleanup();
  }
});

test("a turn's footage comes down at its start and, with what it added, at its end, before the edit is opened to be watched", async () => {
  const home = fixtureHome("claude-footage");
  const asked: string[][] = [];
  const fetching = spyOn(localPreviews, "fetchAll").mockImplementation((_cache, project) => void asked.push(project.media.map((one) => one.id)));
  try {
    const project = home.store.create("Footage", { width: 1920, height: 1080, fps: 30 }).project.id;
    await home.store.update(project, "test", (draft) => void draft.media.push(media({ id: "m1", name: "a.mp4", path: "/a.mp4", kind: "video", duration: 60 })));
    const { agents, queries } = agentsWith(home);
    await agents.send(project, "Add the map", null, null);
    expect(asked).toEqual([["m1"]]);
    // The turn makes a map (a media of its own), then ends.
    await home.store.update(project, "agent", (draft) => void draft.media.push(media({ id: "m2", name: "map.mp4", path: "/map.mp4", kind: "video", duration: 8 })));
    const q = queries[0]!;
    q.push({ type: "system", subtype: "init", session_id: "session-1" });
    q.push({ type: "result", subtype: "success", is_error: false, usage: {} });
    q.end();
    await settle();
    expect(agents.withChat(project).running).toBe(false);
    expect(asked.at(-1)).toEqual(["m1", "m2"]);
  } finally {
    fetching.mockRestore();
    home.cleanup();
  }
});

test("a chat saved from the Codex days starts a new Claude conversation, and stopping interrupts the query", async () => {
  const home = fixtureHome("claude-stop");
  try {
    const project = home.store.create("Claude stop", { width: 1920, height: 1080, fps: 30 }).project.id;
    const { agents, asked, queries } = agentsWith(home);
    // Read back as a saved Codex chat is: no provider Claude Code can resume.
    const saved = readChat(JSON.stringify({ provider: "codex", thread: "codex-thread", model: "gpt-6", entries: [] }));
    expect([saved.provider, saved.thread]).toEqual([null, "codex-thread"]);
    Object.assign(agents.withChat(project), saved);

    await agents.send(project, "Go", null, null);
    expect(asked[0]!.options.resume).toBeUndefined();
    expect(asked[0]!.options.model).toBe("claude-opus-5-5");

    await agents.stop(project);
    expect(queries[0]!.interrupted()).toBe(true);
    await settle();
    const chat = agents.withChat(project);
    expect(chat.running).toBe(false);
    expect(chat.entries.at(-1)?.text).toBe("Stopped.");
  } finally {
    home.cleanup();
  }
});


test("a person-cancelled job is remembered only until the project's next turn starts", () => {
  const key = jobs.keyOf("clean", "p1");
  jobs.notePersonCancel(key);
  expect(jobs.personCancelled(key)).toBe(true);
  jobs.clearPersonCancels("p1");
  expect(jobs.personCancelled(key)).toBe(false);
});

/** A project with the agent on Claude Code, for one test. */
function claudeProject(name: string, hangs = false) {
  const home = fixtureHome(name);
  const project = home.store.create(name, { width: 1920, height: 1080, fps: 30 }).project.id;
  return { home, project, ...agentsWith(home, hangs) };
}

test("a stop claude code never answers ends the turn after the grace, closing it", async () => {
  const { home, project, agents, queries } = claudeProject("claude-hung", true);
  const saved = { ...timing };
  const timers: (() => void)[] = [];
  timing.later = (_ms, work) => timers.push(work);
  timing.sleep = async () => {};
  try {
    await agents.send(project, "Go", null, null);
    await agents.stop(project);
    expect(queries[0]!.interrupted()).toBe(true);
    expect(agents.withChat(project).running).toBe(true);
    for (const work of timers) work();
    await settle();
    const chat = agents.withChat(project);
    expect(chat.running).toBe(false);
    expect(queries[0]!.closed()).toBe(true);
    expect(chat.entries.at(-1)?.text).toBe("Stopped.");
  } finally {
    Object.assign(timing, saved);
    home.cleanup();
  }
});

test("a turn its agent stopped answering is ended, and edit quitting ends the rest", async () => {
  const { home, project, agents, queries } = claudeProject("claude-stall");
  try {
    await agents.send(project, "Go", null, null);
    queries[0]!.push({ type: "system", subtype: "init", session_id: "session-1" });
    await settle();
    agents.checkStalls(timing.now() + STALL_MS / 2);
    expect(agents.withChat(project).running).toBe(true);
    agents.checkStalls(timing.now() + STALL_MS + 1000);
    await settle();
    let chat = agents.withChat(project);
    expect(chat.running).toBe(false);
    expect(queries[0]!.closed()).toBe(true);
    expect(chat.entries.at(-1)?.text).toContain("The agent stopped answering");

    await agents.send(project, "Carry on", null, null);
    expect(agents.withChat(project).running).toBe(true);
    agents.shutdown();
    await settle();
    chat = agents.withChat(project);
    expect(chat.running).toBe(false);
    expect(queries[1]!.closed()).toBe(true);
    expect(chat.entries.at(-1)?.text).toStartWith("Edit was closed during this turn. Back within 10 minutes (a restart), it carries on by itself");
  } finally {
    home.cleanup();
  }
});

test("a restart carries on the turns its quit cut short, in the same conversation; a quit long ago doesn't", async () => {
  const { home, project, agents, queries } = claudeProject("claude-restart");
  // The turns as jobs.json lists them (kind `turn`).
  const turns = () => jobs.list(home.home, "turn").filter(jobs.live);
  try {
    await agents.send(project, "Start the editing workflow", null, null);
    queries[0]!.push({ type: "system", subtype: "init", session_id: "session-1" });
    await settle();
    agents.shutdown();
    await settle();
    expect(turns().map((job) => job.project)).toEqual([project]);

    // The new process: the chat read back from disk.
    const after = agentsWith(home);
    // Before it carries on (serve.ts waits up to 20 s for sign-in), the cut turn counts as running: no restart cuts it again.
    expect(after.agents.hasRunningTurns()).toBe(true);
    await after.agents.resumeInterrupted();
    await settle();
    // Listed still: the turn carrying on is running.
    expect(turns().map((job) => job.project)).toEqual([project]);
    expect(after.asked.length).toBe(1);
    expect(after.asked[0]!.options.resume).toBe("session-1");
    expect(after.asked[0]!.prompt).toStartWith("(Edit, automatically) Edit restarted while you were working");
    expect(after.agents.withChat(project).running).toBe(true);
    after.agents.shutdown();
    await settle();

    // A crash (no shutdown) leaves the turn listed as it started it.
    const crashed = agentsWith(home);
    await crashed.agents.send(project, "Go on", null, null);
    expect(turns().map((job) => job.project)).toEqual([project]);
    const back = agentsWith(home);
    await back.agents.resumeInterrupted();
    await settle();
    expect(back.asked[0]!.prompt).toStartWith("(Edit, automatically) Edit restarted");
    back.agents.shutdown();
    crashed.agents.shutdown();
    await settle();

    // A turn that ended leaves nothing listed.
    const done = agentsWith(home);
    await done.agents.send(project, "One more", null, null);
    done.queries[0]!.push({ type: "result", subtype: "success", is_error: false, usage: {} });
    done.queries[0]!.end();
    await settle();
    expect(done.agents.withChat(project).running).toBe(false);
    expect(turns()).toEqual([]);
  } finally {
    home.cleanup();
  }
});

test("a running turn whose row left the table is listed again, so a restart still carries it on", async () => {
  const { home, project, agents } = claudeProject("claude-relisted");
  const turns = () => jobs.list(home.home, "turn").filter(jobs.live);
  try {
    await agents.send(project, "Start the editing workflow", null, null);
    await settle();
    expect(turns().map((job) => job.project)).toEqual([project]);
    jobs.end(home.home, jobs.keyOf("turn", project));
    expect(turns()).toEqual([]);
    // The agent's next look at its running turns (every minute).
    (agents as unknown as { noteRunning(): void }).noteRunning();
    expect(turns().map((job) => job.project)).toEqual([project]);
    agents.shutdown();
    await settle();
    expect(turns().map((job) => job.project)).toEqual([project]);
  } finally {
    home.cleanup();
  }
});

test("a session claude code no longer has is started again as a new conversation in the same turn", async () => {
  const { home, project, agents, asked, queries } = claudeProject("claude-gone");
  try {
    agents.withChat(project).provider = "claude";
    agents.withChat(project).thread = "session-gone";
    await agents.send(project, "And the outro", null, null);
    expect(asked[0]!.options.resume).toBe("session-gone");
    queries[0]!.push({ type: "result", subtype: "error_during_execution", is_error: true, errors: ["No conversation found with session ID: session-gone"], usage: {} });
    queries[0]!.end();
    await settle();
    expect(asked.length).toBe(2);
    expect(asked[1]!.options.resume).toBeUndefined();
    expect(asked[1]!.prompt).toStartWith("(Edit, automatically) The earlier conversation couldn't be picked up again");
    expect(asked[1]!.prompt).toEndWith("\n\nAnd the outro");
    let chat = agents.withChat(project);
    expect(chat.running).toBe(true);
    expect(chat.thread).toBeNull();
    queries[1]!.push({ type: "system", subtype: "init", session_id: "session-2" });
    queries[1]!.push({ type: "result", subtype: "success", is_error: false, usage: {} });
    queries[1]!.end();
    await settle();
    chat = agents.withChat(project);
    expect(chat.running).toBe(false);
    expect(chat.thread).toBe("session-2");
    expect(chat.entries.filter((item) => item.kind === "user").length).toBe(1);
    expect(chat.entries.some((item) => item.kind === "error")).toBe(false);
  } finally {
    home.cleanup();
  }
});

test("a new conversation started for a lost one is told what was said before (#104)", async () => {
  const { home, project, agents, asked, queries } = claudeProject("claude-recap");
  try {
    const chat = agents.withChat(project);
    chat.provider = "claude";
    chat.thread = "session-gone";
    const at = { at: 1, updated: 1 };
    chat.entries.push(
      { id: "u1", kind: "user", text: "Edit this one for Daily Interrogation", ...at },
      { id: "t1", kind: "tool", text: "", tool: "watch_footage", status: "done", ...at },
      { id: "t2", kind: "tool", text: "", tool: "clean_watermark", status: "done", ...at },
      { id: "t3", kind: "tool", text: "", tool: "clean_watermark", status: "done", ...at },
      { id: "th", kind: "thinking", text: "hmm", ...at },
      { id: "a1", kind: "assistant", text: "Cleaned the  watermark\nat top right; the intro is next.", ...at },
    );
    await agents.send(project, "And the outro", null, null);
    queries[0]!.push({ type: "result", subtype: "error_during_execution", is_error: true, errors: ["No conversation found with session ID: session-gone"], usage: {} });
    queries[0]!.end();
    await settle();
    expect(asked[1]!.options.resume).toBeUndefined();
    expect(asked[1]!.prompt).toBe(
      "(Edit, automatically) The earlier conversation couldn't be picked up again, so this is a new one: get_edit_context shows what's already done. What was said before, oldest first:\n\n" +
        "Me: Edit this one for Daily Interrogation\n(you ran watch_footage, clean_watermark ×2)\nYou: Cleaned the watermark at top right; the intro is next.\n\nMy message:\n\nAnd the outro",
    );
  } finally {
    home.cleanup();
  }
});

test("a recap keeps the newest of a long chat and says the rest was left out", () => {
  const entries = Array.from({ length: 40 }, (_, i) => ({ id: `e${i}`, kind: i % 2 === 0 ? "user" : "assistant", text: `${i} ${"word ".repeat(200)}`, at: i, updated: i }));
  entries.push({ id: "now", kind: "user", text: "the message now", at: 99, updated: 99 });
  const recap = recapOf(entries);
  expect(recap.length).toBeLessThanOrEqual(6000 + 40);
  expect(recap).toStartWith("(earlier turns left out)\n");
  expect(recap).toContain("You: 39 word");
  expect(recap).not.toContain("the message now");
  expect(recap.split("\n").every((line) => line.length <= 606)).toBe(true);
  expect(recapOf([{ id: "now", kind: "user", text: "first", at: 1, updated: 1 }])).toBe("");
});

test("a chat saved mid-tool reads back with that tool stopped", () => {
  const home = fixtureHome("claude-reload");
  try {
    const project = home.store.create("Reload", { width: 1920, height: 1080, fps: 30 }).project.id;
    const entries = [{ id: "t1", kind: "tool", text: "", tool: "watch_footage", status: "running", at: 1, updated: 1 }];
    fs.writeFileSync(home.store.chatPath(project), JSON.stringify({ provider: "claude", thread: "s", model: null, effort: null, entries }));
    const agents = new Agents(home.store, home.home, 7700);
    expect(agents.withChat(project).entries[0]!.status).toBe("stopped");
  } finally {
    home.cleanup();
  }
});

test("a refused sign-in mid-turn is told as one to fix, not Anthropic's raw error", () => {
  expect(claude.signInProblem("Failed to authenticate. API Error: 401 {\"type\":\"error\",\"error\":{\"type\":\"authentication_error\",\"message\":\"OAuth access token is invalid\"}}")).toBe(true);
  expect(claude.signInProblem("Invalid API key · Please run /login")).toBe(true);
  expect(claude.signInProblem("Claude Code stopped: it reached its limit of turns.")).toBe(false);
  expect(claude.SIGN_IN_AGAIN).toContain("/login");
});

function browserRecovery(agents: Agents) {
  let authenticated = false;
  let finishLogin!: () => void;
  let opened!: () => void;
  const opening = new Promise<void>((resolve) => { opened = resolve; });
  const login = new Promise<void>((resolve) => { finishLogin = resolve; });
  let logins = 0;
  agents.claudeSupport.runtime = {
    find: async () => "/test/claude",
    async run(command, _cwd, signal) {
      if (command[1] === "auth" && command[2] === "login") {
        logins++;
        opened();
        await Promise.race([login, new Promise((_, reject) => signal.addEventListener("abort", () => reject(signal.reason), { once: true }))]);
        authenticated = true;
        return { code: 0, out: "Login successful" };
      }
      if (command[1] === "auth") return { code: 0, out: '{"loggedIn":true,"authMethod":"claude.ai"}' };
      if (command[1] === "-p") return { code: authenticated ? 0 : 1, out: JSON.stringify({ type: "result", subtype: "success", is_error: !authenticated, result: authenticated ? "OK" : "authentication_error: OAuth access token is invalid (401)" }) };
      return { code: 0, out: "Healthy" };
    },
  };
  return { opening, finishLogin, logins: () => logins };
}

test("an auth refusal opens one login and resends the saved message once without duplicating the chat", async () => {
  const home = fixtureHome("claude-sign-in-replay");
  const { agents, asked, queries } = agentsWith(home);
  const recovery = browserRecovery(agents);
  try {
    const project = home.store.create("Login", { width: 1920, height: 1080, fps: 30 }).project.id;
    await agents.send(project, "Research this case", null, null);
    queries[0]!.push({ type: "system", subtype: "init", session_id: "saved-session" });
    queries[0]!.push({ type: "result", subtype: "success", is_error: true, result: "authentication_error: OAuth access token is invalid (401)" });
    queries[0]!.end();
    await recovery.opening;
    expect(agents.withChat(project).running).toBe(false);
    expect(agents.claudeSetup().phase).toBe("signing_in");
    recovery.finishLogin();
    await agents.claudeSupport.settled();
    await settle();
    expect(asked).toHaveLength(2);
    expect(asked[1]!.prompt).toBe("Research this case");
    expect(asked[1]!.options.resume).toBe("saved-session");
    expect(agents.withChat(project).entries.filter((item) => item.kind === "user")).toHaveLength(1);
    expect(recovery.logins()).toBe(1);
    // A second rejection stays actionable without opening another browser.
    queries[1]!.push({ type: "result", subtype: "success", is_error: true, result: "authentication_error: 401" });
    queries[1]!.end();
    await settle();
    expect(recovery.logins()).toBe(1);
    expect(agents.claudeSetup().phase).toBe("needs_login");
  } finally { agents.shutdown(); home.cleanup(); }
});

test("Stop and New Chat discard a message waiting for sign-in", async () => {
  for (const cancel of ["stop", "reset"] as const) {
    const home = fixtureHome(`claude-sign-in-${cancel}`);
    const { agents, asked, queries } = agentsWith(home);
    const recovery = browserRecovery(agents);
    try {
      const project = home.store.create("Login", { width: 1920, height: 1080, fps: 30 }).project.id;
      await agents.send(project, "Research this case", null, null);
      queries[0]!.push({ type: "result", subtype: "success", is_error: true, result: "authentication_error: 401" });
      queries[0]!.end();
      await recovery.opening;
      if (cancel === "stop") await agents.stop(project); else agents.reset(project);
      recovery.finishLogin();
      await agents.claudeSupport.settled();
      await settle();
      expect(asked).toHaveLength(1);
      expect(agents.withChat(project).running).toBe(false);
    } finally { agents.shutdown(); home.cleanup(); }
  }
});

test("a message awaiting sign-in survives a restart", async () => {
  const home = fixtureHome("claude-sign-in-restart");
  let { agents, asked, queries } = agentsWith(home);
  const recovery = browserRecovery(agents);
  try {
    const project = home.store.create("Login", { width: 1920, height: 1080, fps: 30 }).project.id;
    await agents.send(project, "Research this case", null, null);
    queries[0]!.push({ type: "result", subtype: "success", is_error: true, result: "authentication_error: 401" });
    queries[0]!.end();
    await recovery.opening;
    agents.shutdown();
    await agents.claudeSupport.settled();
    ({ agents, asked, queries } = agentsWith(home));
    const next = browserRecovery(agents);
    agents.claudeSetup("login");
    await next.opening;
    next.finishLogin();
    await agents.claudeSupport.settled();
    await settle();
    expect(asked).toHaveLength(1);
    expect(asked[0]!.prompt).toBe("Research this case");
    expect(agents.withChat(project).entries.filter((item) => item.kind === "user")).toHaveLength(1);
  } finally { agents.shutdown(); home.cleanup(); }
});

test("a project that moved to another Mac is not edited after sign-in", async () => {
  const home = fixtureHome("claude-sign-in-lock");
  const { agents, asked, queries } = agentsWith(home);
  const recovery = browserRecovery(agents);
  const original = home.store.mayWrite;
  try {
    const project = home.store.create("Login", { width: 1920, height: 1080, fps: 30 }).project.id;
    await agents.send(project, "Research this case", null, null);
    queries[0]!.push({ type: "result", subtype: "success", is_error: true, result: "authentication_error: 401" });
    queries[0]!.end();
    await recovery.opening;
    home.store.mayWrite = async () => { throw new Error("Project is now open on another Mac"); };
    recovery.finishLogin();
    await agents.claudeSupport.settled();
    await settle();
    expect(asked).toHaveLength(1);
    expect(agents.withChat(project).entries.at(-1)?.text).toContain("another Mac");
  } finally { home.store.mayWrite = original; agents.shutdown(); home.cleanup(); }
});

test("a turn whose Edit tools didn't connect starts again by itself, never asking for a restart (card 1, Oct 28)", async () => {
  const { home, project, agents, queries } = claudeProject("claude-tools-missing");
  const sleep = timing.sleep;
  timing.sleep = async () => {};
  try {
    await agents.send(project, "start the editing workflow", null, null);
    queries[0]!.push({ type: "system", subtype: "init", session_id: "session-1", mcp_servers: [{ name: "edit", status: "failed" }] });
    await settle();
    // Stopped and started again, the same message, before the agent says a word.
    expect(queries[0]!.closed()).toBe(true);
    expect(queries.length).toBe(2);
    queries[1]!.push({ type: "system", subtype: "init", session_id: "session-1", mcp_servers: [{ name: "edit", status: "connected" }] });
    await settle();
    expect(queries.length).toBe(2);
    expect(agents.withChat(project).running).toBe(true);
    expect(agents.withChat(project).entries.some((entry) => entry.kind === "error")).toBe(false);
    expect(editToolsFailed({ type: "system", subtype: "init", mcp_servers: [{ name: "edit", status: "pending" }] })).toBe(false);
  } finally {
    timing.sleep = sleep;
    agents.shutdown();
    home.cleanup();
  }
});

test("a resumed session is told once what changed in the tools; a fresh one isn't", async () => {
  const home = fixtureHome("claude-tools");
  try {
    const project = home.store.create("Tools test", { width: 1920, height: 1080, fps: 30 }).project.id;
    const { agents, asked, queries } = agentsWith(home);
    const finish = async (index: number, session: string) => {
      const q = queries[index]!;
      q.push({ type: "system", subtype: "init", session_id: session });
      q.push({ type: "result", subtype: "success", is_error: false, usage: {} });
      q.end();
      await settle();
    };
    // A fresh session: no note, and the build's tools are kept with the chat.
    await agents.send(project, "Look at the intro", null, null);
    expect(asked[0]!.prompt).toBe("Look at the intro");
    await finish(0, "session-1");
    const now = toolChanges.current();
    expect(agents.withChat(project).tools?.hash).toBe(now.hash);
    // Saved and read back with the chat.
    const saved = JSON.parse(fs.readFileSync(home.store.chatPath(project), "utf8")) as { tools?: { hash?: string } };
    expect(saved.tools?.hash).toBe(now.hash);
    // The session last saw an older build: look_at_media without pick, no wait or listen.
    const older = structuredClone(now.tools);
    older.look_at_media = older.look_at_media!.filter((arg) => arg !== "pick");
    delete older.wait;
    delete older.listen;
    agents.withChat(project).tools = toolChanges.schemaOf(older);
    await agents.send(project, "Find a shot of the house", null, null);
    expect(asked[1]!.options.resume).toBe("session-1");
    expect(asked[1]!.prompt).toBe(
      "(Edit updated since this chat last looked at its tools: look_at_media gained pick; new tools listen, wait. Use what's new where it fits; the tools' current descriptions say how.)\n\nFind a shot of the house",
    );
    await finish(1, "session-1");
    // Told once: the next turn on the same build carries no note.
    await agents.send(project, "And the outro", null, null);
    expect(asked[2]!.prompt).toBe("And the outro");
    expect(toolChanges.changes(now, now)).toBe("");
  } finally {
    home.cleanup();
  }
});

test("a turn Edit starts on a background event (the end-of-turn check found something) is marked as Edit's own, kept so across a restart; the person's aren't", async () => {
  const home = fixtureHome("claude-edit-event");
  try {
    const project = home.store.create("Event test", { width: 1920, height: 1080, fps: 30 }).project.id;
    const { agents } = agentsWith(home);
    await agents.send(project, `${EDIT_EVENT} Taking their watermarks out of the footage is done: 3 pieces cleaned.`, null, null);
    const users = () => agents.withChat(project).entries.filter((item) => item.kind === "user");
    expect(users().map((item) => item.by)).toEqual(["edit"]);
    const saved = JSON.parse(JSON.stringify(agents.chat(project))) as { entries: { by?: string }[] };
    expect(saved.entries[0]!.by).toBe("edit");
    const kept = JSON.parse(fs.readFileSync(home.store.chatPath(project), "utf8")) as { entries: { kind: string; by?: string }[] };
    expect(kept.entries.find((item) => item.kind === "user")?.by).toBe("edit");
  } finally {
    home.cleanup();
  }
});

test("files attached to a message: pictures go to Claude as pictures, the rest named, and the chat keeps them", async () => {
  const home = fixtureHome("claude-attached");
  try {
    const project = home.store.create("Attached test", { width: 1920, height: 1080, fps: 30 }).project.id;
    // A real picture for sips to scale (1×1 PNG).
    const picture = `${home.dir}/shot.png`;
    fs.writeFileSync(picture, Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==", "base64"));
    await home.store.update(project, "test", (edited) => {
      edited.media.push(media({ id: "m1", name: "shot.png", path: picture, kind: "image", duration: 5 }));
    });
    const { agents, asked } = agentsWith(home);

    await agents.send(project, "what do you see here?", null, null, "", [
      { name: "shot.png", kind: "image", media: "m1" },
      { name: "brief.pdf", kind: "file", file: "brief.pdf" },
    ]);
    const prompt = asked[0]!.prompt;
    expect(typeof prompt).not.toBe("string");
    const messages: claude.UserMessage[] = [];
    for await (const message of prompt as AsyncIterable<claude.UserMessage>) messages.push(message);
    const content = messages[0]!.message.content as { type: string; text?: string; source?: { data: string; media_type: string } }[];
    expect(content[0]!.type).toBe("image");
    expect(content[0]!.source!.media_type).toBe("image/jpeg");
    expect(Buffer.from(content[0]!.source!.data, "base64").subarray(0, 2)).toEqual(Buffer.from([0xff, 0xd8]));
    const words = content[1]!.text!;
    expect(words).toContain("what do you see here?");
    expect(words).toContain('"shot.png": image media m1, the picture above');
    expect(words).toContain('"brief.pdf": a file (read_upload name "brief.pdf")');

    // The chat shows the message as it was written, with its files; kept across a restart.
    const user = agents.withChat(project).entries.find((item) => item.kind === "user")!;
    expect(user.text).toBe("what do you see here?");
    expect(user.attachments).toEqual([
      { name: "shot.png", kind: "image", media: "m1" },
      { name: "brief.pdf", kind: "file", file: "brief.pdf" },
    ]);
    const saved = JSON.parse(JSON.stringify(agents.chat(project))) as { entries: { attachments?: unknown }[] };
    expect(saved.entries[0]!.attachments).toEqual(user.attachments);
  } finally {
    home.cleanup();
  }
});

test("a resumed conversation claude refuses before its first call (too long, a picture it won't take) starts again as a new one, once per turn", async () => {
  const refusals = [
    "Prompt is too long",
    'API Error: 400 {"type":"error","error":{"type":"invalid_request_error","message":"messages.12.content.1.image.source.base64: image exceeds 5 MB maximum"}}',
  ];
  expect(refusals.every(stuckConversation)).toBe(true);
  expect(stuckConversation("API Error: 529 overloaded_error")).toBe(false);
  for (const refusal of refusals) {
    const { home, project, agents, asked, queries } = claudeProject("claude-stuck");
    try {
      agents.withChat(project).provider = "claude";
      agents.withChat(project).thread = "session-big";
      await agents.send(project, "And the outro", null, null);
      queries[0]!.push({ type: "result", subtype: "success", is_error: true, result: refusal, usage: {} });
      queries[0]!.end();
      await settle();
      expect(asked.length).toBe(2);
      expect(asked[1]!.options.resume).toBeUndefined();
      expect(asked[1]!.prompt).toStartWith("(Edit, automatically) The earlier conversation couldn't be picked up again");
      expect(asked[1]!.prompt).toEndWith("\n\nAnd the outro");
      expect(agents.withChat(project).running).toBe(true);
      // Refused again in the new one: said, not tried a third time.
      queries[1]!.push({ type: "result", subtype: "success", is_error: true, result: refusal, usage: {} });
      queries[1]!.end();
      await settle();
      expect(asked.length).toBe(2);
      expect(agents.withChat(project).running).toBe(false);
      expect(agents.withChat(project).entries.at(-1)?.kind).toBe("error");
    } finally {
      agents.shutdown();
      home.cleanup();
    }
  }
  // Refused after a call went through: the turn ends as before (the next turn's resume is refused at once, and starts afresh).
  const { home, project, agents, asked, queries } = claudeProject("claude-stuck-late");
  try {
    agents.withChat(project).provider = "claude";
    agents.withChat(project).thread = "session-big";
    await agents.send(project, "And the outro", null, null);
    queries[0]!.push(stream({ type: "message_start", message: { usage: {} } }));
    queries[0]!.push({ type: "result", subtype: "success", is_error: true, result: "Prompt is too long", usage: {} });
    queries[0]!.end();
    await settle();
    expect(asked.length).toBe(1);
    expect(agents.withChat(project).thread).toBe("session-big");
  } finally {
    agents.shutdown();
    home.cleanup();
  }
});

/** `timing.later` caught: the plan's wait is the one over a minute (the others are a turn's settle). */
function laterCaught() {
  const saved = { ...timing };
  const timers: { ms: number; work: () => void }[] = [];
  timing.later = (ms, work) => void timers.push({ ms, work });
  const planTimers = () => timers.filter((one) => one.ms > 60_000);
  return { timers, planTimers, restore: () => Object.assign(timing, saved) };
}

test("a plan used up mid-chat holds the person's message, says when it goes, and sends it at the reset, through a restart", async () => {
  const home = fixtureHome("claude-plan");
  const later = laterCaught();
  let { agents, asked, queries } = agentsWith(home);
  try {
    const project = home.store.create("Plan", { width: 1920, height: 1080, fps: 30 }).project.id;
    await agents.send(project, "Research this case", null, null);
    queries[0]!.push({ type: "system", subtype: "init", session_id: "session-1" });
    queries[0]!.push({ type: "result", subtype: "success", is_error: true, result: "You've hit your 5-hour limit", usage: {} });
    queries[0]!.end();
    await settle();
    let chat = agents.withChat(project);
    expect(chat.running).toBe(false);
    const held = chat.entries.at(-1)!;
    expect(held.kind).toBe("error");
    expect(held.text).toMatch(/^Your Claude plan is used up until .+\. Your message goes then\.$/u);
    expect(later.planTimers()).toHaveLength(1);
    // Another message while the plan is known used up isn't asked into it: held the same way.
    await agents.send(project, "And this one", null, null);
    expect(asked).toHaveLength(1);
    expect(agents.withChat(project).entries.at(-1)?.text).toStartWith("Your Claude plan is used up until");

    // Edit restarts before the reset: the message is read back and goes then.
    agents.shutdown();
    later.timers.length = 0;
    ({ agents, asked, queries } = agentsWith(home));
    expect(later.planTimers()).toHaveLength(1);
    planLimit.reset();
    for (const one of later.planTimers()) one.work();
    await settle();
    expect(asked).toHaveLength(1);
    expect(asked[0]!.prompt).toBe("And this one");
    expect(asked[0]!.options.resume).toBe("session-1");
    chat = agents.withChat(project);
    expect(chat.running).toBe(true);
    expect(chat.entries.filter((item) => item.kind === "user").map((item) => item.text)).toEqual(["Research this case", "And this one"]);
    expect(chat.entries.at(-1)).toMatchObject({ kind: "error", status: "done", text: "Your Claude plan is back. Your message went." });
    ends(queries[0]!);
    await settle();
    expect(agents.withChat(project).running).toBe(false);
    expect(JSON.parse(fs.readFileSync(join(home.home, "agent", "claude-pending.json"), "utf8"))).toEqual([]);
  } finally {
    later.restore();
    planLimit.reset();
    agents.shutdown();
    home.cleanup();
  }
});

test("a plan used up for days isn't waited for: the chat says when it's back, plainly", async () => {
  const { home, project, agents, queries } = claudeProject("claude-plan-weekly");
  const later = laterCaught();
  try {
    const far = new Date(Date.now() + 3 * 86_400_000);
    const hour = far.getHours() % 12 === 0 ? 12 : far.getHours() % 12;
    const month = far.toLocaleString("en-US", { month: "short" });
    await agents.send(project, "Research this case", null, null);
    queries[0]!.push({ type: "result", subtype: "success", is_error: true, result: `You've hit your weekly limit · resets ${month} ${far.getDate()}, ${hour}${far.getHours() < 12 ? "am" : "pm"}`, usage: {} });
    queries[0]!.end();
    await settle();
    expect(agents.withChat(project).entries.at(-1)?.text).toMatch(/^Your Claude plan is used up until .+\. Send your message again then\.$/u);
    expect(later.planTimers()).toHaveLength(0);
  } finally {
    later.restore();
    planLimit.reset();
    agents.shutdown();
    home.cleanup();
  }
});

test("a busy model's 'trying again' line is plain, and answered once a retry goes through", async () => {
  const { home, project, agents, asked, queries } = claudeProject("claude-busy-line");
  const saved = { ...timing };
  timing.sleep = async () => {};
  try {
    await agents.send(project, "Go", null, null);
    queries[0]!.push({ type: "result", subtype: "error_during_execution", errors: ['API Error: 529 {"type":"error","error":{"type":"overloaded_error"}}'], usage: {} });
    queries[0]!.end();
    await askedCount(asked, 2);
    const line = agents.withChat(project).entries.find((item) => item.kind === "error")!;
    expect(line.text).toBe("Claude is busy. Trying again in 20 s (1 of 3).");
    expect(line.detail).toContain("overloaded_error");
    ends(queries[1]!);
    await settle();
    expect(agents.withChat(project).entries.find((item) => item.id === line.id)?.status).toBe("done");
  } finally {
    Object.assign(timing, saved);
    agents.shutdown();
    home.cleanup();
  }
});

test("a turn a crash left that isn't carried on (away too long, or cut short too often) says so in its chat, and the person hears", async () => {
  const home = fixtureHome("claude-turn-lost");
  const notified = spyOn(notices, "notify");
  const file = join(home.home, "jobs.json");
  const edit = (change: (job: Record<string, number>) => void) => {
    const listed = JSON.parse(fs.readFileSync(file, "utf8")) as Record<string, number>[];
    for (const job of listed) change(job);
    fs.writeFileSync(file, JSON.stringify(listed));
  };
  const runs: ReturnType<typeof agentsWith>[] = [];
  try {
    const project = home.store.create("Lost", { width: 1920, height: 1080, fps: 30 }).project.id;
    // A crash (no shutdown), and Edit back 11 minutes later.
    runs.push(agentsWith(home));
    await runs[0]!.agents.send(project, "Go on", null, null);
    edit((job) => { job.updated_ms = (job.updated_ms ?? 0) - 11 * 60_000; });
    runs.push(agentsWith(home));
    await runs[1]!.agents.resumeInterrupted();
    await settle();
    expect(runs[1]!.asked).toHaveLength(0);
    expect(runs[1]!.agents.withChat(project).entries.at(-1)).toMatchObject({ kind: "error", text: TURN_LOST });
    expect(notified.mock.calls.some(([notice]) => notice.title === "The agent stopped" && notice.body.endsWith(TURN_LOST))).toBe(true);
    expect(jobs.list(home.home, "turn").filter(jobs.live)).toEqual([]);

    // Cut short by a restart too often: given up, and said the same way.
    notified.mockClear();
    runs.push(agentsWith(home));
    await runs[2]!.agents.send(project, "Again", null, null);
    edit((job) => { job.attempts = 2; });
    runs.push(agentsWith(home));
    await runs[3]!.agents.resumeInterrupted();
    await settle();
    expect(runs[3]!.asked).toHaveLength(0);
    expect(runs[3]!.agents.withChat(project).entries.at(-1)).toMatchObject({ kind: "error", text: TURN_LOST });
    expect(notified.mock.calls.some(([notice]) => notice.body.endsWith(TURN_LOST))).toBe(true);
  } finally {
    notified.mockRestore();
    for (const run of runs) run.agents.shutdown();
    home.cleanup();
  }
});

test("a message sent while an Edit V2 turn is still starting queues at once, not behind the start (Sphe, Nov 17)", async () => {
  const { home, project, agents, asked, queries } = await hqProject("claude-hq-queue-starting");
  const before = agentHooks.beforeTurn;
  let started!: () => void;
  const starting = new Promise<void>((resolve) => { started = resolve; });
  // The turn's start held (the cloud's comments caught up first, serve.ts).
  agentHooks.beforeTurn = async () => starting;
  try {
    const first = agents.send(project, "Make the evidence board", null, null);
    await settle();
    expect(agents.withChat(project).running).toBe(true);
    const next = await Promise.race([agents.message(project, "Make it red", null, null, "", [], null, "s2"), Bun.sleep(500).then(() => "held" as const)]);
    expect(next).not.toBe("held");
    expect((next as Queued).text).toBe("Make it red");
    expect(agents.withChat(project).queue.map((one) => one.sendId)).toEqual(["s2"]);
    started();
    await first;
    ends(queries[0]!);
    await askedCount(asked, 2);
    expect(String(asked[1]!.prompt)).toContain("Make it red");
  } finally {
    started();
    agentHooks.beforeTurn = before;
    agents.shutdown();
    home.cleanup();
  }
});

test("a message sent during a sign-in in progress doesn't hold the chat: its turn shows, and the next one queues at once", async () => {
  const { home, project, agents, asked, queries } = await hqProject("claude-hq-setup-busy");
  let finish!: () => void;
  const holding = new Promise<void>((resolve) => { finish = resolve; });
  agents.claudeSupport.runtime = {
    find: async () => { await holding; return "/test/claude"; },
    async run(command) {
      if (command[1] === "auth") return { code: 0, out: '{"loggedIn":true,"authMethod":"claude.ai"}' };
      if (command[1] === "-p") return { code: 0, out: JSON.stringify({ type: "result", subtype: "success", is_error: false, result: "OK" }) };
      return { code: 0, out: "ok" };
    },
  };
  try {
    agents.claudeSetup("diagnose");
    const first = agents.send(project, "Make the evidence board", null, null);
    await settle();
    expect(agents.withChat(project).running).toBe(true);
    const next = await Promise.race([agents.message(project, "Make it red", null, null, "", [], null), Bun.sleep(500).then(() => "held" as const)]);
    expect(next).not.toBe("held");
    expect((next as Queued).text).toBe("Make it red");
    finish();
    await first;
    expect(asked).toHaveLength(1);
    ends(queries[0]!);
    await askedCount(asked, 2);
    expect(String(asked[1]!.prompt)).toContain("Make it red");
  } finally {
    finish();
    agents.shutdown();
    home.cleanup();
  }
});

test("a turn Edit starts itself after the person's (the end-of-turn check's fix) carries on their message: they're told it's done once, not again after it", async () => {
  // Nov 21: the person got a second "Changes are done" after the end check's fix turn.
  const home = fixtureHome("claude-one-notice");
  const later = timing.later;
  timing.later = (_ms, work) => void Promise.resolve().then(work);
  const heard: { how: string; notice: notices.Notice }[] = [];
  const viewer = notices.connect((text) => heard.push(JSON.parse(text) as (typeof heard)[number]));
  notices.heard(viewer, JSON.stringify({ type: "attention", focused: true, path: "/" }));
  try {
    const project = home.store.create("One notice", { width: 1920, height: 1080, fps: 30 }).project.id;
    const { agents, queries } = agentsWith(home);
    const answer = async (index: number, text: string) => {
      for (let tries = 0; queries.length <= index && tries < 100; tries++) await settle();
      const q = queries[index]!;
      q.push({ type: "system", subtype: "init", session_id: "session-one" });
      q.push({ type: "assistant", parent_tool_use_id: null, message: { content: [{ type: "text", text }] } });
      q.push({ type: "result", subtype: "success", is_error: false, usage: {} });
      q.end();
      for (let tries = 0; agents.runningProjects().length > 0 && tries < 100; tries++) await settle();
      await settle();
    };
    await agents.send(project, "Make the title red", null, null);
    await answer(0, "The title is red.");
    expect(heard.map((one) => one.notice.title)).toEqual(["Changes are done"]);
    // Edit's own turn on what its check found: its answer is in the chat, and no second notice.
    await agents.send(project, EDIT_EVENT, null, null, " Your turn has ended, and Edit ran the edit's checks again.");
    await answer(1, "I also fixed the caption that ran off the frame.");
    expect(heard.map((one) => one.notice.title)).toEqual(["Changes are done"]);
    // The person's next message is told again.
    await agents.send(project, "Now make it blue", null, null);
    await answer(2, "Blue.");
    expect(heard.map((one) => one.notice.title)).toEqual(["Changes are done", "Changes are done"]);
  } finally {
    timing.later = later;
    notices.resetForTests();
    home.cleanup();
  }
});

test("an inherited Claude token pasted with the terminal's line breaks reaches Claude Code whole", () => {
  const env = claude.environment({ CLAUDE_CODE_OAUTH_TOKEN: "sk-ant-oat01-abc\ndef \r\n", ANTHROPIC_API_KEY: " sk-ant-api03-xyz\n", HOME: "/home/a b" });
  expect(env.CLAUDE_CODE_OAUTH_TOKEN).toBe("sk-ant-oat01-abcdef");
  expect(env.ANTHROPIC_API_KEY).toBe("sk-ant-api03-xyz");
  expect(env.HOME).toBe("/home/a b");
  expect(env.DISABLE_AUTOUPDATER).toBe("1");
});
