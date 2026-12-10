// `edit card` (#141): a Trello card as Edit understands it, read only — its
// board, list, title, labels and script links, the channel Edit picks for it,
// and the Writer script or edit project already made from it. `--move <list>`
// (#187) is the one write: the relay moves the card to that list on its board.

import { ago, api, checkFlags, flags, wantHelp, type WriterScriptRef } from "./cli_client.ts";
import { defaultChannel, type Channel } from "./cli_new.ts";
import { readTrelloCard, type TrelloCardForScript } from "./cli_writer_start.ts";

export const CARD_USAGE = "usage: edit card <trello-card-url> [--move <list name>] [--json]";

interface ProjectRow {
  id: string;
  short: string;
  name: string;
}

/** Whether a project's script source is this Trello card (the slug after the id is optional). */
export function sourceIsCard(source: string | null | undefined, card: Pick<TrelloCardForScript, "id">): boolean {
  return typeof source === "string" && new RegExp(`(?:^|/)trello\.com/c/${card.id}(?:[/?#]|$)`, "iu").test(source);
}

function text(card: TrelloCardForScript, script: WriterScriptRef | null, project: ProjectRow | null, channel: Channel | null): string {
  const lines = [
    `${card.name} · ${card.url}`,
    `Board: ${card.boardName ?? "unknown"} · List: ${card.listName ?? "unknown"}`,
    `Labels: ${(card.labels ?? []).length > 0 ? (card.labels ?? []).join(", ") : "none"}`,
    `Channel: ${channel === null ? "unknown" : channel.title}${channel !== null && card.channel === channel.key ? " (the card's)" : channel !== null ? " (the one Edit would pick)" : ""}`,
  ];
  if (script !== null) lines.push(`Script: ${script.title} (${script.short} · ${script.id}) · ${script.status}${script.stage ? ` (${script.stage})` : ""} · changed ${ago(script.updatedAt)}`);
  else lines.push("Script: none yet");
  if (script?.editProject) lines.push(`Project: ${script.editProject.name} (${script.editProject.short} · ${script.editProject.id})`);
  else if (project !== null) lines.push(`Project: ${project.name} (${project.short} · ${project.id})`);
  else lines.push("Project: none yet");
  lines.push("", "Links:");
  if (card.lines.length === 0) lines.push("  none found");
  else lines.push(...card.lines.map((line) => `  ${line}`));
  if (card.problem) lines.push("", card.problem);
  return lines.join("\n");
}

/** Finds the script for `card`: first by the card link saved on it, then (older scripts) by its exact title. */
export function scriptForCard(card: TrelloCardForScript, scripts: readonly WriterScriptRef[]): WriterScriptRef | null {
  return scripts.find((one) => one.trello === card.url) ?? scripts.find((one) => one.title.toLowerCase() === card.name.toLowerCase()) ?? null;
}

export async function run(args: string[]): Promise<void> {
  const given = flags(args);
  if (wantHelp(given)) {
    console.log(CARD_USAGE);
    return;
  }
  checkFlags(given, ["move"], CARD_USAGE);
  const [link, ...extra] = given.rest;
  if (link === undefined || extra.length > 0) throw new Error(CARD_USAGE);
  const move = given.get("move");
  if (given.has("move") && move === undefined) throw new Error(CARD_USAGE);
  if (move !== undefined) {
    const moved = await api<{ name: string; url: string; boardName: string | null; listName: string }>("POST", "/api/writer/trello/move", { link, list: move });
    console.log(given.json ? JSON.stringify(moved, null, 2) : `${moved.name}: moved to ${moved.listName}${moved.boardName ? ` on ${moved.boardName}` : ""}`);
    return;
  }
  const [card, scriptsAnswer, projectsAnswer, channelsAnswer] = await Promise.all([
    readTrelloCard(link),
    api<{ scripts: WriterScriptRef[] }>("GET", "/api/host/writer-scripts"),
    api<{ projects: { id: string; short: string; name: string; channel?: string | null; script_source?: string | null }[] }>("GET", "/api/host/projects"),
    api<{ channels: Channel[] }>("GET", "/api/channels"),
  ]);
  const script = scriptForCard(card, scriptsAnswer.scripts);
  const direct = script === null ? (projectsAnswer.projects.find((one) => sourceIsCard(one.script_source, card)) ?? projectsAnswer.projects.find((one) => one.name.toLowerCase() === card.name.toLowerCase()) ?? null) : null;
  const project = direct === null ? null : { id: direct.id, short: direct.short, name: direct.name };
  const channels = channelsAnswer.channels;
  const own = typeof card.channel === "string" ? (channels.find((one) => one.key === card.channel) ?? null) : null;
  const picked = own ?? defaultChannel(channels, projectsAnswer.projects.map((one) => ({ id: one.id, channel: one.channel ?? null })))?.channel ?? null;
  if (given.json) console.log(JSON.stringify({ card, script, project, channel: picked }, null, 2));
  else console.log(text(card, script, project, picked));
}

