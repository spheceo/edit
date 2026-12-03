// `edit models [--refresh]` (#47, Dec 2: nothing said which names `edit do --model` takes, which is the default, or
// what effort a turn runs at; the answer meant reading ~/.edit/agent/claude-models.json, which still said Fable 5.1).
// The same list as the app's model menu (`GET /api/agent/models`, agent_models.ts): Claude Code's own models, each
// alias with the id it resolves to, its name and the efforts it takes; Edit's default for an edit's turn; and what
// each chat's latest turn ran on and spent. `--refresh` asks Claude Code for the list now.

import { ago, api, checkFlags, flags, table, turnWords, wantHelp, width } from "./cli_client.ts";
import { shortId } from "./short_id.ts";

const USAGE = "usage: edit models [--refresh] [--json]";

type Models = {
  rows: { alias: string; resolved: string | null; name: string; description: string; efforts: string[] }[];
  default: { model: string; name: string; effort: string };
  used: { chat: string; project: string; model: string; effort: string | null; budget_usd: number | null; spent_usd: number | null; started: number; ended: number | null }[];
  fetched_ms: number;
};

/** The most recent turns listed. */
const USED_MOST = 15;

export async function run(args: string[]): Promise<void> {
  const given = flags(args);
  if (wantHelp(given)) {
    console.log(USAGE);
    return;
  }
  checkFlags(given, ["refresh"], USAGE);
  if (given.rest.length > 0) throw new Error(USAGE);
  const models = await api<Models>("GET", `/api/agent/models${given.has("refresh") ? "?refresh=true" : ""}`);
  if (given.json) {
    console.log(JSON.stringify(models, null, 2));
    return;
  }
  const isDefault = (row: Models["rows"][number]) => row.resolved === models.default.model || row.alias === models.default.model;
  const lines = [
    table(
      models.rows.map((row) => ({ model: `${row.alias}${isDefault(row) ? " (default)" : ""}`, id: row.resolved === null || row.resolved === row.alias ? "" : row.resolved, name: row.name, efforts: row.efforts.join(" ") || "none" })),
      ["model", "id", "name", "efforts"],
      ["efforts", "id", "model"],
      width(),
      ["name"],
    ),
    "",
    `Default for an edit's turn: ${models.default.name} (${models.default.model}), effort ${models.default.effort}; a project's own pick in the app's menu holds for it`,
    `Listed by Claude Code ${ago(models.fetched_ms) || "just now"} ago (edit models --refresh asks again); edit do --model <model> --effort <level> picks one for a turn`,
  ];
  if (models.used.length > 0) {
    // A project's id or its sub-agent's ("<id>~review"): the project's short id, the sub-agent's name beside it.
    const label = (one: Models["used"][number]) => `${shortId(one.project)}${one.chat === one.project ? "" : ` ${one.chat.slice(one.project.length).replace(/^\W+/u, "")}`}`;
    lines.push(
      "",
      "Latest turns:",
      table(
        models.used.slice(0, USED_MOST).map((one) => ({ project: label(one), turn: turnWords(one), when: one.ended === null ? "running" : `${ago(one.ended)} ago` })),
        ["project", "turn", "when"],
        ["turn"],
      ),
    );
  }
  console.log(lines.join("\n"));
}
