// `edit chat`, `edit lessons` and `edit channel` (#42): a project's agent chat read without opening it (this
// machine's, the cloud's newer copy, or where it is when neither has it), every teaching call found (those in a
// batch too) with what it answered, what a channel is taught (its group's, put-away items, the draft and what was
// asked of it), the check against it, and the commands' lines on a terminal and in a pipe.

import { afterAll, afterEach, beforeAll, expect, spyOn, test } from "bun:test";

import * as fs from "node:fs";
import * as os from "node:os";
import * as nodePath from "node:path";

import * as accounts from "../src/accounts.ts";
import * as agentLibrary from "../src/agent_library.ts";
import { Agents, readChat as agentChat } from "../src/agent.ts";
import * as channels from "../src/channels.ts";
import { startsServer } from "../src/cli.ts";
import { flags, table } from "../src/cli_client.ts";
import * as changes from "../src/changes.ts";
import { callsText, channelText, checkText, lastOf, matchChannel, parseWatermarkLookFlags, rememberArgs, run as runTeaching, talkText, taughtText, type Call, type Taught } from "../src/cli_teaching.ts";
import * as claude from "../src/claude.ts";
import * as cloud from "../src/cloud.ts";
import { Cloud } from "../src/cloud_projects.ts";
import { respond } from "../src/http/server.ts";
import { buildRouter } from "../src/routes.ts";
import { callers, IN_APP } from "../src/mcp/registry.ts";
import { agentCalls } from "../src/store.ts";
import { keepsAnswer, readsAsRule } from "../src/teaching.ts";
import * as draft from "../src/teaching_draft.ts";
import { chatSavedAt, hooks, lessonNameOf, missingEffectFindings, talk, teachingCalls, type ChatEntry } from "../src/teaching_read.ts";
import * as teachingConflicts from "../src/teaching_conflicts.ts";
import { fixtureHome } from "./helpers/home.ts";
import { MockServer } from "./mocks/server.ts";

let mock: MockServer;
let restore: () => void;

beforeAll(() => {
  mock = MockServer.start();
  restore = mock.useEnv({ EDIT_RELAY_TOKEN: "cloud-token" });
  cloud.timing.sleep = async () => {};
});
afterAll(() => {
  restore();
  mock.stop();
});
afterEach(() => {
  accounts.resetForTests();
  agentLibrary.useSkillsForTests([]);
  channels.useChannelsForTests([]);
});

const SIZE = { width: 1920, height: 1080, fps: 30 };
const DAY = 86_400_000;

async function ask(app: ReturnType<typeof fixtureHome>["app"], method: string, path: string, body?: unknown) {
  const response = (await respond(app, buildRouter(), new Request(`http://localhost:7700${path}`, { method, headers: { host: "localhost:7700", "content-type": "application/json" }, ...(body === undefined ? {} : { body: JSON.stringify(body) }) }), null))!;
  return { status: response.status, body: (await response.json()) as Record<string, unknown> };
}

/** A chat as agent.ts keeps it. */
const chatFile = (entries: Partial<ChatEntry>[], savedAt: number) => JSON.stringify({ provider: "claude", thread: null, model: null, effort: null, entries: entries.map((one, at) => ({ id: `e${at}`, text: "", at: 1000 + at, updated: 1000 + at, ...one })), savedAt });

const remember = (skill: string, text: string, reason: string) => JSON.stringify({ skill, text, reason });

test("teaching calls are found where they were made, those inside a batch too, each with its answer and the person's words", async () => {
  const entries: ChatEntry[] = [
    { id: "u1", kind: "user", text: "From now on people pop-ups use the glass photo viewer.", at: 1000 },
    { id: "t1", kind: "tool", tool: "remember", status: "done", text: "skill: cut-ins", detail: remember("cut-ins", "People pop-ups: glass-photo-viewer.", "Sphe: from now on people pop-ups use the glass photo viewer"), result: "Remembered as cut-ins (version 4) in this channel's edit style", at: 1001 },
    { id: "t2", kind: "tool", tool: "mcp__edit__remember", status: "failed", text: "Not kept yet: it contradicts what's taught already", detail: remember("pins", "Blue pins.", "Sphe: blue pins"), at: 1002 },
    { id: "t3", kind: "tool", tool: "render_frame", status: "done", text: "time: 4", detail: "{}", at: 1003 },
    {
      id: "t4",
      kind: "tool",
      tool: "batch",
      status: "done",
      text: "calls: …",
      detail: JSON.stringify({ calls: [{ tool: "update_clip", args: { clip_id: "c1" } }, { tool: "remember", args: { skill: "outro", text: "End on the mugshot.", reason: "Sphe: always end on the mugshot" } }, { tool: "archive_in_library", args: { kind: "effect", name: "glass-timeline" } }], keep_going: true }),
      result: "[1] update_clip: done\n[2] remember: FAILED: at most 400 characters\n[3] archive_in_library: glass-timeline is put away",
      at: 1004,
    },
    // A batch before answers were kept: its calls take the batch's status, none of its words.
    { id: "t5", kind: "tool", tool: "batch", status: "done", text: "calls: …", detail: JSON.stringify({ calls: [{ tool: "draft_teaching", args: { lessons: [{ name: "hospital-red", text: "Hospitals glow red.", said: "Sphe: I like the red" }], asked: ["hospital-red"] } }] }), at: 1005 },
    { id: "a1", kind: "assistant", text: "Kept it. Should hospitals glow red on every video?", at: 1006 },
  ];
  const calls = await teachingCalls(entries);
  expect(calls.map((one) => [one.tool, one.name, one.status, one.in_batch, one.result])).toEqual([
    ["remember", "cut-ins", "done", false, "Remembered as cut-ins (version 4) in this channel's edit style"],
    ["remember", "pins", "failed", false, "Not kept yet: it contradicts what's taught already"],
    ["remember", "outro", "failed", true, "FAILED: at most 400 characters"],
    ["archive_in_library", "glass-timeline", "done", true, "glass-timeline is put away"],
    ["draft_teaching", "hospital-red", "done", true, null],
  ]);
  expect(calls[0]).toMatchObject({ what: "People pop-ups: glass-photo-viewer.", quote: "Sphe: from now on people pop-ups use the glass photo viewer" });
  expect(calls[4]).toMatchObject({ what: "drafted lesson hospital-red [edit]: Hospitals glow red.; asked about hospital-red", quote: "Sphe: I like the red" });
  // --since: only what came after.
  expect((await teachingCalls(entries, 1004)).map((one) => one.name)).toEqual(["outro", "glass-timeline", "hospital-red"]);
  // The conversation: each message with the tool calls before it.
  expect((await talk(entries)).map((one) => [one.who, one.tools])).toEqual([
    ["person", 0],
    ["agent", 5],
  ]);
  // Which calls' answers the agent keeps: the teaching tools, and a batch holding one.
  expect(keepsAnswer("remember", {})).toBe(true);
  expect(keepsAnswer("mcp__edit__teach_drafted", {})).toBe(true);
  expect(keepsAnswer("batch", { calls: [{ tool: "add_clip" }, { tool: "save_to_library" }] })).toBe(true);
  expect(keepsAnswer("batch", { calls: [{ tool: "add_clip" }] })).toBe(false);
  expect(keepsAnswer("render_frame", {})).toBe(false);
});

test("the agent keeps a teaching call's answer in the chat (a batch's holding one too), and the kept chat reads it back", async () => {
  const home = fixtureHome("teaching-answer");
  try {
    const project = home.store.create("Answers", SIZE).project.id;
    const agents = new Agents(home.store, home.home, 7700);
    const queue: unknown[] = [];
    const waiting: { wake: (() => void) | null } = { wake: null };
    let ended = false;
    agents.findClaude = async () => "/test/claude";
    agents.listClaudeModels = async () => [];
    agents.claudeQuery = async () => {
      async function* messages() {
        for (;;) {
          while (queue.length > 0) yield queue.shift();
          if (ended) return;
          await new Promise<void>((resolve) => (waiting.wake = resolve));
        }
      }
      return Object.assign(messages(), { interrupt: async () => undefined, close: () => {} }) as unknown as claude.Query;
    };
    const push = (one: unknown) => {
      queue.push(one);
      waiting.wake?.();
    };
    await agents.send(project, "Remember the outro", null, null);
    const use = (id: string, name: string, input: unknown) => push({ type: "assistant", parent_tool_use_id: null, message: { content: [{ type: "tool_use", id, name, input }] } });
    const result = (id: string, text: string) => push({ type: "user", parent_tool_use_id: null, message: { content: [{ type: "tool_result", tool_use_id: id, content: [{ type: "text", text }] }] } });
    push({ type: "system", subtype: "init", session_id: "s1" });
    use("toolu_1", "mcp__edit__remember", { skill: "outro", text: "End on the mugshot.", reason: "Sphe: always" });
    result("toolu_1", "Remembered as outro (version 2) in this channel's edit style");
    use("toolu_2", "mcp__edit__get_edit_context", {});
    result("toolu_2", "{\"clips\":[]}");
    use("toolu_3", "mcp__edit__batch", { calls: [{ tool: "save_to_library", args: { kind: "effect", name: "board" } }] });
    result("toolu_3", "[1] save_to_library: board is version 3 in the library");
    push({ type: "result", subtype: "success", is_error: false, usage: {} });
    ended = true;
    waiting.wake?.();
    for (let i = 0; i < 30; i++) await Bun.sleep(0);
    const tools = agents.withChat(project).entries.filter((one) => one.kind === "tool");
    expect(tools.map((one) => [one.tool, one.result ?? null])).toEqual([
      ["remember", "Remembered as outro (version 2) in this channel's edit style"],
      ["get_edit_context", null],
      ["batch", "[1] save_to_library: board is version 3 in the library"],
    ]);
    // Kept in the chat's file, and read back from it.
    const kept = agentChat(fs.readFileSync(home.store.chatPath(project), "utf8"));
    expect(kept.entries.filter((one) => one.kind === "tool").map((one) => one.result ?? null)).toEqual(["Remembered as outro (version 2) in this channel's edit style", null, "[1] save_to_library: board is version 3 in the library"]);
    agents.shutdown();
  } finally {
    home.cleanup();
  }
});

test("a chat is read without opening its project: this machine's, the cloud's newer copy, and where it is when neither has it", async () => {
  const { app, store, home, cleanup } = fixtureHome("teaching-chat", { machine: "this-mac" });
  new Cloud(home, "this-mac").attach(store);
  try {
    accounts.signedInForTests(["edit.bodycam"]);
    // A project here, its chat beside it.
    const here = store.create("Here", SIZE).project.id;
    fs.writeFileSync(store.chatPath(here), chatFile([{ kind: "user", text: "Always cut on the beat." }, { kind: "user", text: "(Edit, automatically) The import is in." }, { kind: "assistant", text: "Done." }], 100));
    let read = await ask(app, "GET", `/api/host/projects/${here}/chat?view=user`);
    expect(read.status).toBe(200);
    expect(read.body).toMatchObject({ from: "here", saved_ms: 100, messages: [{ who: "person", text: "Always cut on the beat." }] });
    // The cloud's copy is newer (the project went on elsewhere): that one.
    mock.cloud.put(`edit/chats/${here}.json`, chatFile([{ kind: "user", text: "Never cut on the beat." }], 200));
    read = await ask(app, "GET", `/api/host/projects/${here}/chat?view=talk`);
    expect(read.body).toMatchObject({ from: "cloud", messages: [{ who: "person", text: "Never cut on the beat." }] });

    // A project only in the cloud, being edited on kenobi: never opened here, nor its lock taken.
    const away = "p1795000000000-4242";
    mock.cloud.convex.saveElsewhere({ id: away, name: "1986", channel: "ch-felons" }, "kenobi");
    mock.cloud.convex.lockFor(away, "kenobi");
    read = await ask(app, "GET", `/api/host/projects/${away}/chat`);
    expect(read.status).toBe(404);
    expect(read.body.error).toBe("1986's agent chat isn't in the cloud and isn't on this machine: it's on kenobi, which is editing it");
    mock.cloud.put(`edit/chats/${away}.json`, chatFile([{ kind: "user", text: "Use the glass photo viewer from now on." }, { kind: "tool", tool: "remember", status: "done", detail: remember("cut-ins", "Glass photo viewer.", "Sphe") }], 300));
    read = await ask(app, "GET", `/api/host/projects/${away}/chat?view=user,teaching`);
    expect(read.body).toMatchObject({ from: "cloud", project: { name: "1986" }, messages: [{ text: "Use the glass photo viewer from now on." }], calls: [{ tool: "remember", name: "cut-ins" }] });
    expect(store.get(away)).toBeNull();
    expect(fs.existsSync(store.chatPath(away))).toBe(false);
    expect(mock.cloud.convex.locks.get(away)?.holder).toBe("kenobi");
    // Nothing of the read is left behind.
    expect(fs.readdirSync(nodePath.join(store.cacheDir(), "reads"))).toEqual([]);
    // One here whose agent was never asked anything, and when a chat says it was saved, read off its end.
    expect((await ask(app, "GET", `/api/host/projects/${store.create("Fresh", SIZE).project.id}/chat`)).body.error).toBe("Fresh's agent hasn't been asked anything yet");
    expect(chatSavedAt(chatFile([], 1234))).toBe(1234);
    expect(chatSavedAt(JSON.stringify({ savedAt: 99, entries: [] }))).toBe(99);
    // A project this machine doesn't know at all.
    expect((await ask(app, "GET", "/api/host/projects/p1795000000000-1/chat")).body.error).toBe("no such project");
  } finally {
    cleanup();
  }
});


test("a kept chat's big JSON is parsed once while the same saved version is read again (#175)", async () => {
  const { app, store, cleanup } = fixtureHome("teaching-chat-cache");
  try {
    const id = store.create("Cached", SIZE).project.id;
    const text = chatFile([{ kind: "user", text: "Use lower thirds sparingly." }], 100);
    fs.writeFileSync(store.chatPath(id), text);
    let parses = 0;
    const parse = spyOn(hooks, "parse").mockImplementation((given: string) => {
      if (given.startsWith("{\"provider\":\"claude\"")) parses += 1;
      return JSON.parse(given);
    });
    try {
      expect((await ask(app, "GET", `/api/host/projects/${id}/chat?view=user`)).status).toBe(200);
      expect((await ask(app, "GET", `/api/host/projects/${id}/chat?view=user`)).status).toBe(200);
      expect(parses).toBe(1);
      // A new saved version is read again, not served from the old parse.
      const newer = chatFile([{ kind: "user", text: "Use lower thirds sparingly." }, { kind: "assistant", text: "Done." }], 200);
      fs.writeFileSync(store.chatPath(id), newer);
      expect((await ask(app, "GET", `/api/host/projects/${id}/chat?view=user`)).status).toBe(200);
      expect(parses).toBe(2);
    } finally {
      parse.mockRestore();
    }
  } finally {
    cleanup();
  }
});

test("a chat held here with no turn running is read only when nothing kept is newer: never half an answer the turn went on from (#97)", async () => {
  const { app, store, home, cleanup } = fixtureHome("teaching-held", { machine: "this-mac" });
  new Cloud(home, "this-mac").attach(store);
  try {
    accounts.signedInForTests(["edit.bodycam"]);
    const id = store.create("zegcy", SIZE).project.id;
    // Held in memory here since 20:38, mid-answer; the turn went on and its full report was kept at 20:52.
    const at = (hh: number, mm: number) => Date.UTC(2026, 11, 4, hh, mm);
    const half = { id: "a1", kind: "assistant", text: 'Item 4 is done: "AND THE…" now shows at 0:', at: at(20, 38), updated: at(20, 38) };
    const held = { running: false, entries: [{ id: "u1", kind: "user", text: "Fix the four notes.", at: at(20, 30), updated: at(20, 30) }, half] };
    const agents = app.agents as unknown as { chatLoaded: (project: string) => boolean; turn: (project: string) => typeof held };
    agents.chatLoaded = (project) => project === id;
    agents.turn = () => held;
    const report = "All four notes are fixed: the title, the blur at 2:10, the music under the interview, and the end card.";
    fs.writeFileSync(store.chatPath(id), chatFile([{ kind: "user", text: "Fix the four notes.", at: at(20, 30) }, { kind: "assistant", text: report, at: at(20, 38) }], at(20, 52)));
    let read = await ask(app, "GET", `/api/host/projects/${id}/chat?view=talk`);
    expect(read.body).toMatchObject({ from: "here", saved_ms: at(20, 52) });
    expect((read.body.messages as { text: string }[]).at(-1)!.text).toBe(report);
    // A turn running here: the chat as it is now, the answer still being written included.
    held.running = true;
    read = await ask(app, "GET", `/api/host/projects/${id}/chat?view=talk`);
    expect((read.body.messages as { text: string }[]).at(-1)!.text).toBe(half.text);
    // Idle again, and what's held is the newest (kept copies older): the held one.
    held.running = false;
    half.updated = at(21, 0);
    read = await ask(app, "GET", `/api/host/projects/${id}/chat?view=talk`);
    expect(read.body).toMatchObject({ from: "here", saved_ms: at(21, 0) });
    expect((read.body.messages as { text: string }[]).at(-1)!.text).toBe(half.text);
  } finally {
    cleanup();
  }
});

test("edit chat --last is the agent's latest message, -n the last N (#97)", () => {
  const messages = [{ at: 1, who: "person", text: "a" }, { at: 2, who: "agent", text: "b" }, { at: 3, who: "person", text: "c" }] as const;
  expect(lastOf(messages, true, null)).toEqual([messages[1]]);
  expect(lastOf(messages, false, 2)).toEqual([messages[1], messages[2]]);
  expect(lastOf(messages, false, 9)).toEqual([...messages]);
  expect(lastOf(messages, false, null)).toEqual([...messages]);
  expect(lastOf([messages[0]], true, null)).toEqual([]);
});

const FELONS = {
  key: "ch-felons", youtubeId: "UC" + "f".repeat(22), handle: "femalefelons", title: "Female Felons", description: "", avatar: null, banner: null, uploads: null, subscribers: 1200, videos: 14, views: 1, country: null, publishedAt: null, fetchedAt: 0,
  narration: { kind: "voice" as const, id: "v9", name: "Mara" }, compilation: false, lanes: { ideas: "", thumbnails: "", script: "", edit: "true crime, women" }, archived: false, addedBy: { name: "Sphe" }, at: 0, group: "gr-0000000001",
};
const TED = { ...FELONS, key: "ch-inspector", youtubeId: "UC" + "t".repeat(22), handle: "inspectorted", title: "Inspector Ted" };
const GROUP = { key: "gr-0000000001", lanes: { ideas: "", thumbnails: "", script: "", edit: "" }, channels: ["ch-felons", "ch-inspector"] };

function seed(key: string, kind: string, name: string, fields: { text?: string; note?: string; archived?: boolean; reason?: string; current?: number; latest?: number; at?: number } = {}) {
  const at = fields.at ?? Date.now();
  mock.cloud.convex.library.set(key, { key, kind, name, current: fields.current ?? 1, latest: fields.latest ?? 1, ...(fields.note ? { note: fields.note } : {}), ...(fields.archived ? { archived: true } : {}), at, by: { name: "Sphe" } });
  mock.cloud.convex.libraryVersions.set(key, Array.from({ length: fields.latest ?? 1 }, (_, n) => ({ key, n: n + 1, ...(kind === "skill" ? { text: fields.text ?? "" } : { files: [] }), ...(fields.reason ? { reason: fields.reason } : {}), at, by: { name: "Sphe" } })));
}

test("what a channel is taught: its own and its group's, put-away ones too, and a project's draft with what was asked of it", async () => {
  const { app, store, cleanup } = fixtureHome("teaching-lessons");
  try {
    accounts.signedInForTests(["edit.bodycam", "agent.teach", "channel.ch-felons", "channel.ch-inspector"]);
    mock.cloud.convex.channels = [FELONS, TED];
    mock.cloud.convex.groups = [GROUP];
    mock.cloud.convex.library.clear();
    mock.cloud.convex.libraryVersions.clear();
    seed("skill:@gr-0000000001--edit/cut-ins", "skill", "cut-ins", { text: "People pop-ups: v1-file-viewer.", note: "Placing cut-ins", reason: "Sphe: pop-ups", current: 3, latest: 4, at: Date.now() - 2 * DAY });
    // #119: the narrow case-intro note became a rule for every subtitle inside the cases, over what the lesson said before.
    const caseKey = "skill:@ch-felons--edit/case-subtitles-match-intro";
    seed(caseKey, "skill", "case-subtitles-match-intro", { text: "Inside the cases, the footage's subtitles are the same as the intro's captions.", reason: "Sphe: the case intros must have captions like the main intro", current: 2, latest: 2 });
    mock.cloud.convex.libraryVersions.get(caseKey)![0] = { ...mock.cloud.convex.libraryVersions.get(caseKey)![0]!, text: "Case-intro captions match the main intro's captions." };
    seed("skill:@ch-felons--edit/outro", "skill", "outro", { text: "End on the mugshot." });
    seed("skill:@gr-0000000001--edit/outro", "skill", "outro", { text: "End on the map." });
    seed("skill:@ch-felons--edit/addon-short-form", "skill", "addon-short-form", { text: "{}" });
    seed("skill:@ch-other--edit/pins", "skill", "pins", { text: "Red pins." });
    seed("template:@gr-0000000001--edit/glass-timeline", "template", "glass-timeline", { archived: true });
    seed("template:@ch-felons--edit/glass-photo-viewer", "template", "glass-photo-viewer");
    seed("sound:@gr-0000000001--edit/whoosh", "sound", "whoosh");
    const project = store.create("1986", SIZE).project.id;
    await store.update(project, "test", (one) => {
      one.channel = "ch-felons";
    });
    draft.write(store, project, { savedAt: 0, lessons: [{ name: "hospital-red", lane: "edit", text: "Hospitals glow red.", said: "Sphe: I like the red", at: 1, asked: true }], effects: [] });
    fs.writeFileSync(
      store.chatPath(project),
      chatFile(
        [
          { kind: "user", text: "Make the hospital red." },
          { kind: "tool", tool: "draft_teaching", status: "done", detail: JSON.stringify({ asked: ["hospital-red"] }) },
          { kind: "assistant", text: "Done, it's red now.\n\nShould hospitals glow red on every video from now on?" },
        ],
        10,
      ),
    );
    const read = await ask(app, "GET", `/api/host/lessons/ch-felons?project=${project}`);
    expect(read.status).toBe(200);
    const taught = read.body as unknown as Taught;
    expect(taught.channel).toEqual({ key: "ch-felons", title: "Female Felons", handle: "femalefelons" });
    expect(taught.group).toEqual({ key: "gr-0000000001", channels: [{ key: "ch-felons", title: "Female Felons" }, { key: "ch-inspector", title: "Inspector Ted" }] });
    expect(taught.lessons.map((one) => [one.name, one.scope, one.kind, one.version, one.latest, one.shadowed, one.text])).toEqual([
      ["case-subtitles-match-intro", "channel", "memory", 2, 2, false, "Inside the cases, the footage's subtitles are the same as the intro's captions."],
      ["cut-ins", "group", "part", 3, 4, false, "People pop-ups: v1-file-viewer."],
      ["outro", "channel", "memory", 1, 1, false, "End on the mugshot."],
      ["outro", "group", "memory", 1, 1, true, "End on the map."],
    ]);
    expect(taught.lessons[1]).toMatchObject({ reason: "Sphe: pop-ups", changed_by: "Sphe", note: "Placing cut-ins" });
    expect(taught.effects.map((one) => [one.kind, one.name, one.scope, one.archived])).toEqual([
      ["effect", "glass-photo-viewer", "channel", false],
      ["sound", "whoosh", "group", false],
      ["effect", "glass-timeline", "group", true],
    ]);
    expect(taught.draft!.items).toMatchObject([{ type: "lesson", name: "hospital-red", question: { text: "Should hospitals glow red on every video from now on?", answer: null } }]);
    // As a person reads it: one line a row on an 80-column terminal, whole lines in a pipe.
    const shown = taughtText(taught, { shortId: "hxlao", name: "1986" }, 80);
    expect(shown.split("\n").every((line) => line.length <= 80)).toBe(true);
    expect(shown).toContain("Female Felons (@femalefelons) · ch-felons\nIn a group with Inspector Ted (gr-0000000001)");
    expect(shown).toMatch(/^outro +edit +group +v1 +\S+ Sphe +overridden +End on the map\.$/mu);
    expect(taughtText(taught, null, Number.POSITIVE_INFINITY)).toMatch(/^cut-ins +edit +group +v3 of 4 .* \(a part, read when: Placing cut-ins\)$/mu);
    expect(shown).toMatch(/^glass-timeline +effect +edit +group +v1 .* put away/mu);

    // A review round fixed outside the chat (#105): its notes with what was done for each, and the changes another agent made.
    const note = (id: string, text: string, fields: Record<string, unknown> = {}) => ({ id, reviewId: "r1", project, version: 1, ms: null, endMs: null, text, author: "Marc", status: "open", parentId: null, createdAt: Date.now(), updatedAt: Date.now(), ...fields });
    fs.writeFileSync(
      nodePath.join(store.home, "reviews.json"),
      JSON.stringify({ cursor: 0, shared: {}, notes: { r1: note("r1", "Make it a default that we always have a riser before a cut-in.", { fix: { clips: [], ranges: [], summary: "riser before each cut-in", at: Date.now() } }), r2: note("r2", "agreed", { parentId: "r1" }) } }),
    );
    changes.start(app);
    await callers.run({ inApp: false, key: "claude-code" }, () => agentCalls.run({ active: true, tool: "add_sound" }, () => store.update(project, "agent", (one) => void (one.name = "1986 (riser)"))));
    await callers.run(IN_APP, () => agentCalls.run({ active: true, tool: "update_clip" }, () => store.update(project, "agent", (one) => void (one.name = "1986"))));

    // The check: the person's messages, the agent's question and the lessons go to the model; a quote not in its lesson is left out.
    let prompt = "";
    const saved = hooks.ask;
    hooks.ask = async (given) => {
      prompt = given;
      return {
        findings: [
          expect.objectContaining({ status: "clashes", instruction: "People pop-ups: v1-file-viewer.", lesson: "cut-ins", line: "People pop-ups: v1-file-viewer.", why: "v1-file-viewer isn't in this channel's effects or sounds" }),
          { status: "broader", instruction: "the case intros must have captions like the main intro", said: "12-06", lesson: "case-subtitles-match-intro", line: "Inside the cases, the footage's subtitles are the same as the intro's captions.", why: "case intros became all in-case subtitles" },
          { status: "overriding", instruction: "the case intros must have captions like the main intro", said: "12-06", lesson: "case-subtitles-match-intro", line: "Inside the cases, the footage's subtitles are the same as the intro's captions.", why: "widened the older case-intro rule" },
          { status: "awaiting", instruction: "Make the hospital red.", said: "11-26", lesson: "", line: "", why: "asked, no answer" },
          { status: "missing", instruction: "no music", said: "11-26", lesson: "nonsense", line: "made up", why: "" },
        ],
      };
    };
    try {
      const checked = await ask(app, "POST", `/api/host/projects/${project}/lessons/check`, {});
      expect(checked.status).toBe(200);
      expect(checked.body.findings).toEqual([
        expect.objectContaining({ status: "clashes", instruction: "People pop-ups: v1-file-viewer.", lesson: "cut-ins", line: "People pop-ups: v1-file-viewer.", why: "v1-file-viewer isn't in this channel's effects or sounds" }),
        { status: "broader", instruction: "the case intros must have captions like the main intro", said: "12-06", lesson: "case-subtitles-match-intro", line: "Inside the cases, the footage's subtitles are the same as the intro's captions.", why: "case intros became all in-case subtitles" },
        { status: "overriding", instruction: "the case intros must have captions like the main intro", said: "12-06", lesson: "case-subtitles-match-intro", line: "Inside the cases, the footage's subtitles are the same as the intro's captions.", why: "widened the older case-intro rule" },
        { status: "awaiting", instruction: "Make the hospital red.", said: "11-26", lesson: "", line: "", why: "asked, no answer" },
        { status: "missing", instruction: "no music", said: "11-26", lesson: "", line: "", why: "" },
      ]);
      // The same missing reference is the whole of a projectless channel check: no model call, no project (#174).
      const channelChecked = await ask(app, "POST", `/api/host/lessons/ch-felons/check`, {});
      expect(channelChecked.status).toBe(200);
      expect(channelChecked.body.project).toBeNull();
      expect((channelChecked.body.findings as Record<string, unknown>[]).some((one) => one.lesson === "cut-ins" && one.why === "v1-file-viewer isn't in this channel's effects or sounds")).toBe(true);

      // A body of null is the whole chat, as no body is.
      expect((await ask(app, "POST", `/api/host/projects/${project}/lessons/check`, null)).status).toBe(200);
      expect(prompt).toContain("Make the hospital red.");
      expect(prompt).toContain("--- cut-ins (part, read when: Placing cut-ins, the group's)\nPeople pop-ups: v1-file-viewer.");
      expect(prompt).toContain("--- outro (memory)\nEnd on the mugshot.");
      expect(prompt).not.toContain("End on the map.");
      expect(prompt).toContain("(kept from the person's words: Sphe: the case intros must have captions like the main intro)");
      expect(prompt).toContain("WHAT THE ACTIVE EDIT LESSONS SAID BEFORE");
      expect(prompt).toContain("--- case-subtitles-match-intro v1");
      expect(prompt).toContain("Case-intro captions match the main intro's captions.");
      expect(prompt).toContain("- effect glass-timeline (PUT AWAY)");
      expect(prompt).toContain('lesson hospital-red: Hospitals glow red. (said: Sphe: I like the red) — asked');
      expect(prompt).toMatch(/THE PROJECT'S REVIEW NOTES, oldest first, each with what was done for it:\n- \[[^\]]+\] on the review, Marc: "Make it a default that we always have a riser before a cut-in\." — done: "riser before each cut-in"$/mu);
      expect(prompt).not.toContain('"agreed"');
      expect(prompt).toMatch(/CHANGES MADE OUTSIDE THE CHAT by other agents, oldest first:\n- \[[^\]]+\] claude-code, add_sound: .+$/mu);
      expect(prompt.split("CHANGES MADE OUTSIDE THE CHAT")[1]).not.toContain("update_clip");
      const words = checkText(checked.body as never, 100);
      expect(words.split("\n").every((line) => line.length <= 100)).toBe(true);
      expect(words.indexOf("Missing (1)")).toBeLessThan(words.indexOf("Clashing with what's taught (1)"));
      expect(words).toContain("Awaiting a decision (1)");
      expect(words).toContain("Broader than the person's words (1)");
      expect(words).toContain("Overriding an older lesson (1)");
      // `edit lessons add`'s server side: one line and a channel, no project or tool JSON (#188).
      const savedConflicts = teachingConflicts.hooks.ask;
      teachingConflicts.hooks.ask = async () => ({ conflicts: [], scope_problems: [] });
      try {
        agentLibrary.useSkillsForTests([]);
        const added = await ask(app, "POST", `/api/host/lessons/ch-felons`, { text: "Never use cold opens in case videos." });
        expect(added.status).toBe(200);
        expect(added.body).toMatchObject({ channel: "ch-felons", name: "never-use-cold-opens-in" });
        expect(String(added.body.said)).toContain("Remembered as never-use-cold-opens-in");
        expect(mock.cloud.convex.libraryVersions.get("skill:@gr-0000000001--edit/never-use-cold-opens-in")?.[0]?.text).toBe("Never use cold opens in case videos.");
      } finally {
        teachingConflicts.hooks.ask = savedConflicts;
      }

      // A project fixed only from outside its chat is checked all the same: no chat is none to read.
      const quiet = store.create("1987", SIZE).project.id;
      await store.update(quiet, "test", (one) => {
        one.channel = "ch-felons";
      });
      expect((await ask(app, "POST", `/api/host/projects/${quiet}/lessons/check`, {})).status).toBe(200);
      expect(prompt).toContain("THE PERSON'S MESSAGES IN THE PROJECT'S CHAT, oldest first:\n(none)");
    } finally {
      hooks.ask = saved;
    }
  } finally {
    cleanup();
  }
});

test("effect references are read deterministically, and add names a lesson from its first words", () => {
  const piece = (name: string, archived = false) => ({ lane: "edit", kind: "effect", name, scope: "channel", category: null, note: null, brief: null, version: 1, latest: 1, archived, shadowed: false, changed_ms: 1, changed_by: null, changed_in: null, key: `template:@ch--edit/${name}` });
  const lesson = (text: string) => ({ lane: "edit", kind: "memory", name: "cut-ins", scope: "channel", note: null, reason: null, version: 1, latest: 1, archived: false, shadowed: false, changed_ms: 1, changed_by: null, changed_in: null, text, key: "skill:@ch--edit/cut-ins" });
  const taught = { channel: { key: "ch", title: "Channel", handle: null }, group: null, lessons: [lesson("People pop-ups: v1-file-viewer.\nUse `never-saved` for the board.\nThe glass-timeline effect ends it.")], effects: [piece("glass-timeline", true)] };
  const found = missingEffectFindings(taught as never);
  expect(found.map((one) => [one.lesson, one.why]).sort()).toEqual([
    ["cut-ins", "glass-timeline is put away in this channel's library"],
    ["cut-ins", "never-saved isn't in this channel's effects or sounds"],
    ["cut-ins", "v1-file-viewer isn't in this channel's effects or sounds"],
  ]);
  expect(missingEffectFindings({ ...taught, lessons: [lesson("Use glass-timeline for the board.")], effects: [piece("glass-timeline")] } as never)).toEqual([]);
  expect(lessonNameOf("Never use cold opens in case videos.")).toBe("never-use-cold-opens-in");
});

test("the commands read only, fit a terminal a row a line, and give whole lines to a pipe", () => {
  for (const command of ["chat", "lessons", "channel"]) expect(startsServer(command, ["x"])).toBe(false);
  expect(startsServer("lessons", ["check", "x"])).toBe(false);
  // A table cut to the terminal: the columns named, in order; a pipe's untouched.
  const rows = [{ name: "cut-ins", says: "People pop-ups use the glass photo viewer,\nnever the old file viewer, and hold for two seconds." }];
  const fitted = table(rows, ["name", "says"], ["says"], 40);
  expect(fitted.split("\n")).toEqual(["name     says", "cut-ins  People pop-ups use the glass p…"]);
  expect(table(rows, ["name", "says"], ["says"], Number.POSITIVE_INFINITY)).toContain("viewer, never the old file viewer");
  expect(table([{ a: "x\ny" }], ["a"])).toBe("a\nx\ny");
  const calls: Call[] = [{ at: Date.UTC(2026, 10, 26, 14, 3), tool: "remember", status: "failed", name: "pins", what: "Blue pins.", quote: "Sphe: blue", result: "Not kept yet: it contradicts what's taught already:\n- pins: red", in_batch: true }];
  expect(callsText(calls, 60).split("\n")[1]!.length).toBeLessThanOrEqual(60);
  const line = callsText(calls, 110).split("\n")[1]!;
  expect(line.length).toBeLessThanOrEqual(110);
  expect(line).toContain("remember  pins  failed (batch): Not kept");
  expect(callsText(calls, Number.POSITIVE_INFINITY)).toContain('"Sphe: blue"');
  // The person's words whole, the agent's cut to a line on a terminal.
  const said = talkText([{ at: 0, who: "person", text: "a ".repeat(60).trim(), tools: 0 }, { at: 0, who: "agent", text: "b ".repeat(60).trim(), tools: 3 }], 50).split("\n");
  expect(said[0]!.length).toBeGreaterThan(50);
  expect(said[1]).toBe("  (3 tool calls)");
  expect(said[2]!.length).toBe(50);
  // A channel by its key, name, handle or a part of it.
  const list = [{ key: "ch-felons", title: "Female Felons", handle: "femalefelons", archived: false }, { key: "ch-inspector", title: "Inspector Ted", handle: "inspectorted", archived: false }];
  expect(matchChannel("@femalefelons", list).map((one) => one.key)).toEqual(["ch-felons"]);
  expect(matchChannel("female felons", list).map((one) => one.key)).toEqual(["ch-felons"]);
  expect(matchChannel("insp", list).map((one) => one.key)).toEqual(["ch-inspector"]);
  expect(matchChannel("ch-", list)).toHaveLength(2);
  expect(matchChannel("xy", list)).toEqual([]);
  // A channel's settings as its page has them.
  const page = { channel: { ...FELONS, watermarkUpload: { sha256: "a", ext: "png" }, watermarkLook: null, trello: null, competitors: "JCS\nDr Insanity" }, taught: { ideas: [], thumbnails: [], script: [], edit: [{ kind: "skill" }, { kind: "template" }] }, group: { key: GROUP.key, channels: GROUP.channels, taught: { ideas: [], thumbnails: [], script: [], edit: [{ kind: "skill" }] } }, addons: [] };
  const shown = channelText(page as never, new Map([["ch-inspector", "Inspector Ted"]]), Number.POSITIVE_INFINITY);
  expect(shown).toMatch(/^narration +Mara \(a voice\)$/mu);
  expect(shown).toMatch(/^style +bodycam \(its narration's\)$/mu);
  expect(shown).toMatch(/^group +Inspector Ted \(gr-0000000001\)$/mu);
  expect(shown).toMatch(/^watermark +uploaded on its page \(png\) · the house look$/mu);
  expect(shown).toMatch(/^edit lane +1 lesson, 1 effect, the group's 1 lesson · true crime, women$/mu);
});

test("edit chat and edit lessons never start Edit, and the teaching tools' help names them", () => {
  const MAIN = nodePath.join(import.meta.dir, "../src/main.ts");
  const run = (args: string[]) => {
    const { FORCE_COLOR: _forced, ...plain } = process.env;
    const done = Bun.spawnSync([process.execPath, MAIN, ...args], { stdin: "ignore", stdout: "pipe", stderr: "pipe", env: { ...plain, NO_COLOR: "1" } });
    return { code: done.exitCode, stdout: done.stdout.toString(), stderr: done.stderr.toString() };
  };
  const home = fs.mkdtempSync(nodePath.join(os.tmpdir(), "edit-cli-teaching-"));
  try {
    const probe = Bun.listen({ hostname: "127.0.0.1", port: 0, socket: { data() {} } });
    const port = String(probe.port);
    probe.stop(true);
    for (const args of [["chat", "hxlao"], ["lessons", "Female Felons"], ["lessons", "check", "hxlao"], ["channel", "felons"]]) {
      expect(run([...args, "--port", port, "--home", home])).toMatchObject({ code: 2, stderr: `edit: Edit isn't running on :${port} (edit start starts it)\n` });
    }
    expect(fs.readdirSync(home)).toEqual([]);
  } finally {
    fs.rmSync(home, { recursive: true, force: true });
  }
  expect(run(["tool", "read_skill", "--help"]).stdout).toContain("To read it: edit lessons <channel> lists the skills by name");
  expect(run(["tool", "--list"]).stdout).toContain("To read, not change: edit chat <project> --teaching");
  expect(run(["help"]).stdout).toContain("edit lessons check <project> [--since 7d]");
  // Teaching has a command of its own, listed (#105).
  expect(run(["help"]).stdout).toContain('edit remember <project> <name> "<lesson>" --reason "<their words>" [--dry-run]');
  expect(run(["tool", "remember", "--help"]).stdout).toContain("edit remember <project> … keeps one (--dry-run checks it first)");
}, 60_000);

test("edit remember: a lesson, or one change of a lesson's words, with the person's words and a dry run (#105, #106)", () => {
  expect(startsServer("remember", ["hxlao", "risers"])).toBe(true);
  expect(rememberArgs(flags(["hxlao", "risers", "A riser before every cut-in.", "--reason", "Marc: make it a default", "--for", "channel", "--dry-run"]))).toEqual({
    project: "hxlao",
    args: { skill: "risers", reason: "Marc: make it a default", text: "A riser before every cut-in.", for: "channel", dry_run: true },
  });
  expect(rememberArgs(flags(["hxlao", "title-card", "--old", "~-40 LUFS", "--new", "", "--reason", "Sphe"]))).toEqual({ project: "hxlao", args: { skill: "title-card", reason: "Sphe", change: [{ old: "~-40 LUFS", new: "" }] } });
  expect(() => rememberArgs(flags(["hxlao", "risers", "A riser."]))).toThrow("usage: edit remember");
  expect(() => rememberArgs(flags(["hxlao", "risers", "--old", "x", "--reason", "Sphe"]))).toThrow("--old and --new go together");
  expect(() => rememberArgs(flags(["hxlao", "risers", "words", "--old", "x", "--new", "y", "--reason", "Sphe"]))).toThrow("not both");
});

test("a note that reads as a rule for every video is told apart from a fix for this one (#105)", () => {
  expect(readsAsRule("Nice. Make it a default that we always have a riser before a cut-in. Thanks")).toBe("Make it a default that we always have a riser before a cut-in.");
  expect(readsAsRule("This applies everywhere and for all future projects as well")).toBe("This applies everywhere and for all future projects as well");
  expect(readsAsRule("cut the pause here")).toBeNull();
  expect(readsAsRule("never mind, it's fine")).toBeNull();
});

test("edit channel watermark: startsServer, flag validation, upload, look update, preview, and clear", async () => {
  expect(startsServer("channel", ["Daily Interrogation"])).toBe(false);
  expect(startsServer("channel", ["Daily Interrogation", "watermark", "/tmp/logo.png"])).toBe(true);
  expect(startsServer("channel", ["Daily Interrogation", "watermark", "preview"])).toBe(true);
  expect(startsServer("channel", ["Daily Interrogation", "--open"])).toBe(true);

  expect(parseWatermarkLookFlags(flags(["--opacity", "0.2", "--size", "0.12", "--speed", "0.05", "--moving"]))).toEqual({ opacity: 0.2, size: 0.12, speed: 0.05, motion: true });
  expect(parseWatermarkLookFlags(flags(["--still"]))).toEqual({ motion: false });
  expect(() => parseWatermarkLookFlags(flags(["--still", "--moving"]))).toThrow(/can't both be set/);
  expect(() => parseWatermarkLookFlags(flags(["--opacity", "2"]))).toThrow(/between/);

  // End-to-end against a tiny mock server exercising upload, look PUT, preview PNG write, and clear.
  const calls: { method: string; path: string; body?: unknown; bytes?: number }[] = [];
  const fakePng = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0]);
  const ch = { ...FELONS, key: "ch-daily", title: "Daily Interrogation", handle: "dailyinterrogation", watermark: null as string | null, watermarkUpload: null as { sha256: string; ext: string } | null, watermarkLook: null as Record<string, unknown> | null };
  const srv = Bun.serve({
    port: 0,
    async fetch(req) {
      const url = new URL(req.url);
      if (url.pathname === "/api/health") return Response.json({ name: "edit", machine: "test", version: "0", busy: [] });
      if (url.pathname === "/api/channels" && req.method === "GET") return Response.json({ channels: [ch] });
      if (url.pathname === "/api/channels/ch-daily" && req.method === "GET") return Response.json({ channel: ch, taught: {}, group: null, addons: [] });
      if (url.pathname === "/api/channels/ch-daily/watermark" && req.method === "POST") {
        const bytes = new Uint8Array(await req.arrayBuffer());
        calls.push({ method: "POST", path: url.pathname, bytes: bytes.length });
        ch.watermarkUpload = { sha256: "a".repeat(64), ext: "png" };
        return Response.json({ channel: ch });
      }
      if (url.pathname === "/api/channels/ch-daily" && req.method === "PUT") {
        const body = await req.json();
        calls.push({ method: "PUT", path: url.pathname, body });
        if ((body as { watermark?: unknown }).watermark === null) { ch.watermark = null; ch.watermarkUpload = null; }
        if ((body as { watermarkLook?: unknown }).watermarkLook !== undefined) ch.watermarkLook = (body as { watermarkLook: Record<string, unknown> | null }).watermarkLook;
        return Response.json({ channel: ch });
      }
      if (url.pathname === "/api/channels/ch-daily/watermark/preview") {
        calls.push({ method: req.method, path: url.pathname + url.search });
        return new Response(fakePng, { headers: { "content-type": "image/png", "x-edit-watermark-frame": "300", "x-edit-watermark-time": "10", "x-edit-watermark-look": JSON.stringify(ch.watermarkLook ?? { opacity: 0.1, size: 0.14, speed: 0.04, motion: true }) } });
      }
      return new Response("not found", { status: 404 });
    },
  });
  const dir = fs.mkdtempSync(nodePath.join(os.tmpdir(), "edit-cli-wm-"));
  const { target } = await import("../src/cli_client.ts");
  const prev = { ...target };
  const log = console.log;
  const out: string[] = [];
  console.log = (...a: unknown[]) => out.push(a.join(" "));
  try {
    target.port = srv.port!;
    target.home = dir;
    target.start = false;
    const logo = nodePath.join(dir, "detective.png");
    const previewOut = nodePath.join(dir, "preview.png");
    fs.writeFileSync(logo, fakePng);
    await runTeaching(["channel", "Daily Interrogation", "watermark", logo, "--opacity", "0.2", "--still", "--preview", "-o", previewOut]);
    expect(fs.existsSync(previewOut)).toBe(true);
    expect(calls.map((c) => `${c.method} ${c.path}`)).toEqual([
      "POST /api/channels/ch-daily/watermark",
      "PUT /api/channels/ch-daily",
      "GET /api/channels/ch-daily/watermark/preview",
    ]);
    expect(calls[1]!.body).toEqual({ watermarkLook: { opacity: 0.2, size: 0.14, speed: 0.04, motion: false } });
    expect(out.join("\n")).toContain("Uploaded watermark for Daily Interrogation");
    expect(out.join("\n")).toContain(previewOut);

    // Preview a local file before uploading + clear.
    calls.length = 0;
    const preOut = nodePath.join(dir, "pre.png");
    await runTeaching(["channel", "Daily Interrogation", "watermark", "preview", "--file", logo, "--at", "0:15", "-o", preOut]);
    expect(fs.existsSync(preOut)).toBe(true);
    expect(calls[0]).toEqual({ method: "POST", path: "/api/channels/ch-daily/watermark/preview?time=15" });

    calls.length = 0;
    await runTeaching(["channel", "Daily Interrogation", "watermark", "clear"]);
    expect(calls[0]).toEqual({ method: "PUT", path: "/api/channels/ch-daily", body: { watermark: null } });
  } finally {
    console.log = log;
    Object.assign(target, prev);
    await srv.stop(true);
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
