// The agent's models as one list for everything that picks one (#47, Dec 2): `edit models`, `edit do --model
// --effort`, and the app's model menu through the same route (`GET /api/agent/models`, media_tools.ts). The list is
// Claude Code's own (agent.ts `claudeModels`: what the person's plan offers, asked of their `claude` and kept in
// `<home>/agent/claude-models.json`), freshened when Edit starts once it's a day old (nightly-108's still said Fable
// 5.1 a week after 5.2 came), or at once with `edit models --refresh`. Nothing of it is written here by hand.
//
// A model or effort named for a turn is checked against that list before anything starts (`checkTurn`): an unknown
// one is refused at once with the names it takes, never when the turn begins. When the list can't be read (Claude Code
// not installed or not answering) the name goes through as given, and Claude Code says what it thinks of it.
//
// What each turn ran on is kept (`<home>/agent/turns-used.json`, the latest of each chat): its model, effort, budget
// and what it spent (at API prices, once Claude Code says so at the turn's end), for `edit models`, `edit agents`,
// `edit tasks` and `edit task`.

import * as fs from "node:fs";

import { EFFORTS } from "@edit/types/models";

import type { ModelInfo } from "./claude.ts";
import { writeAtomic } from "./files.ts";
import { join } from "./paths.ts";

/** One model as `edit models` and the menu list it. */
export interface ModelRow {
  /** What Claude Code is asked for ("opus"). */
  alias: string;
  /** The model id it resolves to now ("claude-opus-5-5"), when Claude Code says. */
  resolved: string | null;
  name: string;
  description: string;
  /** The thinking levels it takes ([] when it takes none). */
  efforts: string[];
}

/** A turn's model, effort, budget and spend: the latest of each chat. */
export interface TurnUse {
  /** The chat's key (a project's id, or its sub-agent's). */
  chat: string;
  project: string;
  model: string;
  effort: string | null;
  budget_usd: number | null;
  /** What it spent at API prices; null until its end says. */
  spent_usd: number | null;
  started: number;
  ended: number | null;
}

const base = (model: string) => model.replace(/\[[^\]]*\]$/u, "");

/** Claude Code's models as rows (its own "default" row left out: Edit picks its default itself). */
export function rows(models: readonly ModelInfo[]): ModelRow[] {
  return models
    .filter((model) => model.value !== "default")
    .map((model) => ({
      alias: model.value,
      resolved: model.resolvedModel ?? null,
      name: model.displayName || model.value,
      description: model.description ?? "",
      efforts: model.supportsEffort === true ? [...(model.supportedEffortLevels ?? [])] : [],
    }));
}

/** The row `model` names: its alias or the id it resolves to ("[1m]" and the like set aside); null when none. */
export function find(models: readonly ModelInfo[], model: string): ModelInfo | null {
  const want = base(model);
  return models.find((one) => one.value === want || one.resolvedModel === want) ?? null;
}

/** "opus (claude-opus-5-5), sonnet (claude-sonnet-5-5)… and 9 older ones by id": the names a turn takes, its aliases first. */
export function names(models: readonly ModelInfo[]): string {
  const all = rows(models);
  const aliased = all.filter((row) => row.resolved !== null && row.resolved !== row.alias);
  if (aliased.length === 0) return all.map((row) => row.alias).join(", ");
  const older = all.length - aliased.length;
  return `${aliased.map((row) => `${row.alias} (${row.resolved})`).join(", ")}${older > 0 ? `, and ${older} older one${older === 1 ? "" : "s"} by id` : ""}`;
}

/**
 * Why a turn can't run on `model` at `effort`, or null when it can. `models` null: the list can't be read, so only
 * the effort's own words are checked. With no model named, the effort is checked against `fallback` (the turn's own).
 */
export function checkTurn(models: readonly ModelInfo[] | null, model: string | null, effort: string | null, fallback: string): string | null {
  if (effort !== null && !(EFFORTS as readonly string[]).includes(effort)) return `effort is ${EFFORTS.join(", ")}, not "${effort}"`;
  if (models === null || models.length === 0) return null;
  const row = find(models, model ?? fallback);
  if (model !== null && row === null) return `"${model}" isn't one of Claude Code's models here: ${names(models)} (edit models lists them)`;
  if (effort === null || row === null) return null;
  const takes = row.supportsEffort === true ? (row.supportedEffortLevels ?? []) : [];
  if (takes.length === 0) return `${row.displayName || row.value} takes no effort level: leave out the effort`;
  if (!(takes as readonly string[]).includes(effort)) return `${row.displayName || row.value} takes effort ${takes.join(", ")}, not "${effort}"`;
  return null;
}

// ------------------------------------------------------------------------- what each turn used

const FILE = "turns-used.json";
/** The most chats remembered (the oldest go first). */
const MOST = 300;

let dir: string | null = null;
let used: Map<string, TurnUse> | null = null;
/** Each chat's turn generation the record is of, so a turn's retries add to its spend and a new turn starts again. */
const generations = new Map<string, number>();

/** Where the record is kept (`<home>/agent`). */
export function use(agentDir: string): void {
  if (dir === agentDir) return;
  dir = agentDir;
  used = null;
  generations.clear();
}

function loaded(): Map<string, TurnUse> {
  if (used !== null) return used;
  used = new Map();
  if (dir === null) return used;
  try {
    const rowsRead = JSON.parse(fs.readFileSync(join(dir, FILE), "utf8")) as unknown;
    if (Array.isArray(rowsRead)) for (const row of rowsRead as TurnUse[]) if (typeof row?.chat === "string" && typeof row.model === "string") used.set(row.chat, row);
  } catch {
    // None kept yet.
  }
  return used;
}

function keep(): void {
  if (dir === null || used === null) return;
  while (used.size > MOST) used.delete(used.keys().next().value!);
  try {
    writeAtomic(join(dir, FILE), JSON.stringify([...used.values()]));
  } catch {
    // Kept again at the next turn.
  }
}

/** A turn starting (or its retry, the same `generation`): what it runs on. */
export function noteTurn(chat: string, project: string, generation: number, model: string, effort: string | null, budget: number | null, now = Date.now()): void {
  const all = loaded();
  const was = all.get(chat);
  const same = generations.get(chat) === generation && was !== undefined;
  generations.set(chat, generation);
  all.delete(chat);
  all.set(chat, { chat, project, model, effort, budget_usd: budget, spent_usd: same ? was.spent_usd : null, started: same ? was.started : now, ended: null });
  keep();
}

/** A turn's run ended: what it spent (Claude Code's result), added to its retries'. */
export function noteEnd(chat: string, spent: number | null, now = Date.now()): void {
  const row = loaded().get(chat);
  if (row === undefined) return;
  row.ended = now;
  if (spent !== null) row.spent_usd = Math.round(((row.spent_usd ?? 0) + spent) * 10_000) / 10_000;
  keep();
}

/** The latest turn of `chat`, or null. */
export function turnOf(chat: string): TurnUse | null {
  return loaded().get(chat) ?? null;
}

/** Every chat's latest turn, the newest first. */
export function turnsUsed(): TurnUse[] {
  return [...loaded().values()].sort((a, b) => b.started - a.started);
}

/** Tests: nothing remembered. */
export function resetForTests(): void {
  dir = null;
  used = null;
  generations.clear();
}
