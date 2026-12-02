// The agent's models as one list (#47): a turn's model and effort checked against Claude Code's own list, and what
// each turn ran on and spent kept for `edit models`, `edit agents` and `edit task`.

import { afterEach, expect, test } from "bun:test";
import * as fs from "node:fs";

import * as agentModels from "../src/agent_models.ts";
import type { ModelInfo } from "../src/claude.ts";
import { scratch } from "./helpers/home.ts";

const ALL = ["low", "medium", "high", "xhigh", "max"] as ModelInfo["supportedEffortLevels"];
const LIST: ModelInfo[] = [
  { value: "default", resolvedModel: "claude-fable-5-2", displayName: "Default (recommended)", description: "Fable 5.2", supportsEffort: true, supportedEffortLevels: ALL },
  { value: "opus", resolvedModel: "claude-opus-5-5", displayName: "Opus 5.5", description: "For complex work", supportsEffort: true, supportedEffortLevels: ALL },
  { value: "fable", resolvedModel: "claude-fable-5-2", displayName: "Fable 5.2", description: "For your toughest challenges", supportsEffort: true, supportedEffortLevels: ALL },
  { value: "haiku", resolvedModel: "claude-haiku-5-5", displayName: "Haiku 5.5", description: "Fastest", supportsEffort: false },
];

afterEach(() => agentModels.resetForTests());

test("a turn's model is one of Claude Code's by alias or id, its effort one that model takes; anything else is refused with the names", () => {
  const opus = "claude-opus-5-5";
  expect(agentModels.checkTurn(LIST, "opus", "high", opus)).toBeNull();
  expect(agentModels.checkTurn(LIST, "claude-fable-5-2", null, opus)).toBeNull();
  expect(agentModels.checkTurn(LIST, "opus[1m]", "max", opus)).toBeNull();
  expect(agentModels.checkTurn(LIST, "gpt-5", null, opus)).toBe('"gpt-5" isn\'t one of Claude Code\'s models here: opus (claude-opus-5-5), fable (claude-fable-5-2), haiku (claude-haiku-5-5) (edit models lists them)');
  expect(agentModels.checkTurn(LIST, null, "extreme", opus)).toBe('effort is low, medium, high, xhigh, max, not "extreme"');
  expect(agentModels.checkTurn(LIST, "haiku", "high", opus)).toBe("Haiku 5.5 takes no effort level: leave out the effort");
  // No model named: the effort is checked against the turn's own.
  expect(agentModels.checkTurn(LIST, null, "low", opus)).toBeNull();
  // The list unread: the name goes as given, the effort's words still checked.
  expect(agentModels.checkTurn(null, "anything", null, opus)).toBeNull();
  expect(agentModels.checkTurn(null, null, "huge", opus)).toContain("effort is");
  expect(agentModels.rows(LIST).map((row) => [row.alias, row.resolved, row.efforts.length])).toEqual([
    ["opus", "claude-opus-5-5", 5],
    ["fable", "claude-fable-5-2", 5],
    ["haiku", "claude-haiku-5-5", 0],
  ]);
});

test("each chat's latest turn is kept with its model, effort, budget and spend; a retry of the same turn adds to its spend, a new turn starts again", () => {
  const { dir, cleanup } = scratch("agent-models");
  try {
    agentModels.use(dir);
    agentModels.noteTurn("p1", "p1", 3, "opus", "high", 5, 1_000);
    agentModels.noteEnd("p1", 0.5, 2_000);
    agentModels.noteTurn("p1", "p1", 3, "opus", "high", 5, 3_000);
    agentModels.noteEnd("p1", 0.34, 4_000);
    expect(agentModels.turnOf("p1")).toEqual({ chat: "p1", project: "p1", model: "opus", effort: "high", budget_usd: 5, spent_usd: 0.84, started: 1_000, ended: 4_000 });
    agentModels.noteTurn("p2", "p2", 1, "fable", null, null, 5_000);
    expect(agentModels.turnsUsed().map((one) => one.chat)).toEqual(["p2", "p1"]);
    // Kept across a restart.
    agentModels.resetForTests();
    agentModels.use(dir);
    expect(agentModels.turnOf("p2")).toMatchObject({ model: "fable", spent_usd: null, ended: null });
    expect(fs.existsSync(`${dir}/turns-used.json`)).toBe(true);
    // A new turn of p1: its spend starts again.
    agentModels.noteTurn("p1", "p1", 4, "sonnet", "low", null, 6_000);
    expect(agentModels.turnOf("p1")).toMatchObject({ model: "sonnet", spent_usd: null, started: 6_000 });
  } finally {
    cleanup();
  }
});
