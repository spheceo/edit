// #119 (Dec 6): a narrow note about a video's case intros was kept as a rule for all in-case subtitles and rode over
// other subtitle lessons. These tests pin the two guards: a lesson never wider than the person's words, and one note
// never rewriting several lessons without the person's explicit yes.

import { afterAll, afterEach, beforeAll, expect, test } from "bun:test";

import * as accounts from "../src/accounts.ts";
import * as agentLibrary from "../src/agent_library.ts";
import * as cloud from "../src/cloud.ts";
import { registerEffectTools } from "../src/effect_tools.ts";
import { dispatch } from "../src/mcp/index.ts";
import { forgetNoteSavesForTests } from "../src/teaching.ts";
import * as teachingConflicts from "../src/teaching_conflicts.ts";
import { fixtureHome } from "./helpers/home.ts";
import { MockServer } from "./mocks/server.ts";

let mock: MockServer;
let restore: () => void;
const asked = teachingConflicts.hooks.ask;

beforeAll(() => {
  mock = MockServer.start();
  restore = mock.useEnv({ EDIT_RELAY_TOKEN: "cloud-token" });
  cloud.timing.sleep = async () => {};
  registerEffectTools();
});

afterAll(() => {
  teachingConflicts.hooks.ask = asked;
  restore();
  mock.stop();
});

afterEach(() => {
  accounts.resetForTests();
  agentLibrary.useSkillsForTests([]);
  forgetNoteSavesForTests();
  teachingConflicts.hooks.ask = async () => ({ conflicts: [], scope_problems: [] });
});

async function call(app: ReturnType<typeof fixtureHome>["app"], project: string, name: string, args: Record<string, unknown>) {
  const answer = ((await dispatch(app, { id: 1, method: "tools/call", params: { name, arguments: args } }, project)) as { result: { content: { text?: string }[]; isError: boolean } }).result;
  return { text: answer.content.map((one) => one.text ?? "").join(" "), isError: answer.isError };
}

const GLOBAL = { name: agentLibrary.GLOBAL, text: "Edit's own workings.", key: agentLibrary.skillKey(agentLibrary.GLOBAL) };

async function project(app: ReturnType<typeof fixtureHome>["app"], channel = "scope-ch") {
  const id = app.store.create("Scope", { width: 1920, height: 1080, fps: 30 }).project.id;
  await app.store.update(id, "test", (one) => {
    one.channel = channel;
  });
  accounts.signedInForTests(["edit.bodycam", "agent.teach", `channel.${channel}`]);
  agentLibrary.useSkillsForTests([GLOBAL]);
  return id;
}

function seedSkill(key: string, name: string, text: string, reason: string) {
  mock.cloud.convex.library.set(key, { key, kind: "skill", name, current: 1, latest: 1, at: Date.now(), by: { name: "Sphe" } });
  mock.cloud.convex.libraryVersions.set(key, [{ key, n: 1, text, reason, at: Date.now(), by: { name: "Sphe" } }]);
}

test("a lesson broader than the person's words is refused before anything is kept, and the model is handed the quote as its hard limit", async () => {
  const { app, cleanup } = fixtureHome("scope-refusal");
  try {
    const id = await project(app);
    const existingKey = "skill:@scope-ch--edit/in-video-subtitles";
    seedSkill(existingKey, "in-video-subtitles", "In-video subtitles are plain white text.", "Sphe: plain subtitles");
    agentLibrary.useSkillsForTests([GLOBAL, { name: "in-video-subtitles", text: "In-video subtitles are plain white text.", key: existingKey, latest: 1 }]);
    let prompt = "";
    teachingConflicts.hooks.ask = async (given) => {
      prompt = given;
      return {
        conflicts: [],
        scope_problems: [{ kind: "broader-than-reason", skill: "case-subtitles-match-intro", line: "Inside the cases, the footage's subtitles are the same as the intro's captions.", subject: "in-case subtitles", why: "case intros became every subtitle inside the cases" }],
      };
    };
    const answer = await call(app, id, "remember", {
      skill: "case-subtitles-match-intro",
      text: "Inside the cases, the footage's subtitles are the same as the intro's captions.",
      reason: "Sphe: the case intros must have captions like the main intro",
    });
    expect(answer.isError).toBe(true);
    expect(answer.text).toContain("Not kept yet: it reaches past the person's words");
    expect(answer.text).toContain("case intros");
    expect(answer.text).toContain("never the cases generally or all in-case subtitles");
    expect(prompt).toContain('The new lesson, "case-subtitles-match-intro"');
    expect(prompt).toContain("THE PERSON'S WORDS THIS IS KEPT FROM (its outer scope):\nSphe: the case intros must have captions like the main intro");
    expect(mock.cloud.convex.library.has("skill:@scope-ch--edit/case-subtitles-match-intro")).toBe(false);
    const dry = await call(app, id, "remember", {
      skill: "case-subtitles-match-intro",
      text: "Inside the cases, the footage's subtitles are the same as the intro's captions.",
      reason: "Sphe: the case intros must have captions like the main intro",
      dry_run: true,
    });
    expect(dry.isError).toBe(false);
    expect(dry.text).toContain("Scope against the person's words: would not be kept as it stands");
    expect(mock.cloud.convex.library.has("skill:@scope-ch--edit/case-subtitles-match-intro")).toBe(false);
    // Even that refused first use counts in the note's turn: a batch can't go on and rewrite another lesson from it.
    teachingConflicts.hooks.ask = async () => ({ conflicts: [], scope_problems: [] });
    const rewrite = await call(app, id, "remember", {
      skill: "in-video-subtitles",
      text: "Inside the cases, every subtitle matches the intro's captions.",
      reason: "Sphe: the case intros must have captions like the main intro",
    });
    expect(rewrite.isError).toBe(true);
    expect(rewrite.text).toContain("One person's note never rewrites another lesson silently");
    expect(mock.cloud.convex.libraryVersions.get(existingKey)).toHaveLength(1);

    // The same model answer about a line the lesson doesn't have is never shown as quoted, and doesn't refuse it.
    const clean = await call(app, id, "remember", {
      skill: "case-intro-captions",
      text: "Case-intro captions match the main intro's captions.",
      reason: "Sphe: the case intros must have captions like the main intro",
    });
    expect(clean.isError).toBe(false);
    expect(mock.cloud.convex.libraryVersions.get("skill:@scope-ch--edit/case-intro-captions")?.[0]).toMatchObject({ reason: "Sphe: the case intros must have captions like the main intro" });
  } finally {
    cleanup();
  }
});

test("a change is checked as the lesson will read whole, with the words it puts in and the quote together", async () => {
  const { app, cleanup } = fixtureHome("scope-change");
  try {
    const id = await project(app);
    const key = "skill:@scope-ch--edit/case-subtitles";
    seedSkill(key, "case-subtitles", "Case-intro captions match the main intro's captions.\nBody subtitles keep their own look.", "Sphe: case intros");
    agentLibrary.useSkillsForTests([{ name: "case-subtitles", text: "Case-intro captions match the main intro's captions.\nBody subtitles keep their own look.", key, latest: 1 }]);
    let prompt = "";
    teachingConflicts.hooks.ask = async (given) => {
      prompt = given;
      return {
        conflicts: [],
        scope_problems: [{ kind: "broader-than-reason", skill: "case-subtitles", line: "Inside the cases, every subtitle matches the intro's captions.", subject: "in-case subtitles", why: "wider than case-intro captions" }],
      };
    };
    const answer = await call(app, id, "remember", {
      skill: "case-subtitles",
      change: [{ old: "Case-intro captions match the main intro's captions.", new: "Inside the cases, every subtitle matches the intro's captions." }],
      reason: "Sphe: the case intros must have captions like the main intro",
    });
    expect(answer.isError).toBe(true);
    expect(answer.text).toContain("wider than the quote");
    expect(prompt).toContain('The new lesson, "case-subtitles", as it will read whole after a change:\nInside the cases, every subtitle matches the intro\'s captions.\nBody subtitles keep their own look.');
    expect(prompt).toContain("The words the change puts in it (check these):\nInside the cases, every subtitle matches the intro's captions.");
    expect(prompt).toContain("THE PERSON'S WORDS THIS IS KEPT FROM (its outer scope):");
    expect(mock.cloud.convex.libraryVersions.get(key)).toHaveLength(1);
  } finally {
    cleanup();
  }
});

test("one note never rewrites a second existing lesson silently; only the person's explicit yes settles it", async () => {
  const { app, cleanup } = fixtureHome("scope-cross");
  try {
    const id = await project(app);
    const existingKey = "skill:@scope-ch--edit/in-video-subtitles";
    seedSkill(existingKey, "in-video-subtitles", "In-video subtitles are plain white text.", "Sphe: plain subtitles");
    agentLibrary.useSkillsForTests([{ name: "in-video-subtitles", text: "In-video subtitles are plain white text.", key: existingKey, latest: 1 }]);
    teachingConflicts.hooks.ask = async () => ({ conflicts: [], scope_problems: [] });
    const reason = "Sphe: the case intros must have captions like the main intro";
    const first = await call(app, id, "remember", {
      skill: "case-intro-captions",
      text: "Case-intro captions match the main intro's captions.",
      reason,
    });
    expect(first.isError).toBe(false);

    const rewrite = await call(app, id, "remember", {
      skill: "in-video-subtitles",
      text: "Inside the cases, every subtitle matches the intro's captions.",
      reason,
    });
    expect(rewrite.isError).toBe(true);
    expect(rewrite.text).toContain("One person's note never rewrites another lesson silently");
    expect(rewrite.text).toContain("case-intro-captions");
    expect(rewrite.text).toContain("in-video-subtitles");
    expect(mock.cloud.convex.libraryVersions.get(existingKey)).toHaveLength(1);
    const dry = await call(app, id, "remember", {
      skill: "in-video-subtitles",
      text: "Inside the cases, every subtitle matches the intro's captions.",
      reason,
      dry_run: true,
    });
    expect(dry.isError).toBe(false);
    expect(dry.text).toContain("Same-note rewrite: refused: Not changed yet: the same note");
    expect(mock.cloud.convex.libraryVersions.get(existingKey)).toHaveLength(1);

    const settled = await call(app, id, "remember", {
      skill: "in-video-subtitles",
      text: "Inside the cases, every subtitle matches the intro's captions.",
      reason,
      settled: "Sphe: yes, change in-video-subtitles exactly that way",
    });
    expect(settled.isError).toBe(false);
    expect(mock.cloud.convex.libraryVersions.get(existingKey)?.at(-1)).toMatchObject({ text: "Inside the cases, every subtitle matches the intro's captions." });
    expect(mock.cloud.convex.libraryVersions.get(existingKey)?.at(-1)?.reason).toContain("settled against what was taught");
  } finally {
    cleanup();
  }
});

test("a broader lesson is refused at draft time too, and the teaching rules tell the agent the case-intro limit", async () => {
  const { keepRule, DRAFT_RULE } = await import("../src/teaching.ts");
  expect(keepRule("video", "keep it with remember")).toContain("if they say the case intros, the lesson governs the case intros alone");
  expect(keepRule("video", "keep it with remember")).toContain("never rewrite another existing lesson wider from it");
  expect(DRAFT_RULE).toContain("the case intros are never the cases or all in-case subtitles");

  const { app, cleanup } = fixtureHome("scope-draft");
  try {
    const id = await project(app, "draft-scope-ch");
    teachingConflicts.hooks.ask = async () => ({
      conflicts: [],
      scope_problems: [{ kind: "broader-than-reason", skill: "case-subtitles", line: "All in-case subtitles match the intro captions.", subject: "in-case subtitles", why: "wider than case intros" }],
    });
    const answer = await call(app, id, "draft_teaching", {
      lessons: [{ name: "case-subtitles", text: "All in-case subtitles match the intro captions.", said: "Sphe: the case intros must have captions like the main intro" }],
    });
    expect(answer.isError).toBe(true);
    expect(answer.text).toContain("Not drafted yet: it reaches past the person's words");
    expect(answer.text).toContain("Rewrite the draft inside those limits");
  } finally {
    cleanup();
  }
});
