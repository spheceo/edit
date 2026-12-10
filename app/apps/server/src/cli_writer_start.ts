// Starting a Writer script from the CLI (`edit script new`, and `edit new` on
// a Trello card): the same routes Home's New script dialog uses. A Trello card
// is read through the relay and expanded to the footage lines Writer parses;
// one footage link starts a YouTube or Drive script, more than one a
// compilation. A script made this way always starts its first build (the
// dialog's default): `--note` is that build's first message.

import { api } from "./cli_client.ts";

export interface TrelloCardForScript {
  id: string;
  url: string;
  name: string;
  board?: string | null;
  boardName?: string | null;
  list?: string | null;
  listName?: string | null;
  labels?: string[];
  lines: string[];
  videos?: number;
  kind?: string;
  channel?: string | null;
  scripted?: boolean;
  problem?: string | null;
}

export interface StartedScript {
  id: string;
  title: string;
  status: string;
  trello?: string;
  firstBuild?: { note: string };
}

const trelloLink = (text: string): boolean => /^https?:\/\/(?:www\.)?trello\.com\/c\//iu.test(text) || /^trello\.com\/c\//iu.test(text);
const driveLink = (text: string): boolean => /^https?:\/\/(?:www\.)?drive\.google\.com\//iu.test(text);


/** True when a footage script hasn't yet been written by its first build: revise can't revise it, and a card's edit can't be made from it. */
export function needsFirstBuild(script: { builtAt?: number; clips?: { id?: string; kind?: string }[] }): boolean {
  return script.builtAt === undefined && !(script.clips ?? []).some((clip) => clip.kind === "cut-in");
}

/** Reads the Trello card `link` through the server, as the New script dialog does. */
export async function readTrelloCard(link: string): Promise<TrelloCardForScript> {
  return await api<TrelloCardForScript>("POST", "/api/writer/trello/card", { link });
}

/**
 * Starts one script from `inputs` (each a YouTube, Drive or Trello-card link),
 * for `channel` (its key). Returns the created script and the card it came from.
 */
export async function startWriterScript(inputs: readonly string[], options: { channel: string; oneCase?: boolean; title?: string; note?: string; build?: boolean; card?: TrelloCardForScript }): Promise<{ script: StartedScript; card: TrelloCardForScript | null }> {
  let card: TrelloCardForScript | null = null;
  const lines: string[] = [];
  for (const input of inputs) {
    if (!trelloLink(input)) {
      lines.push(input);
      continue;
    }
    if (card !== null) throw new Error("One Trello card at a time.");
    card = options.card ?? (await readTrelloCard(input));
    lines.push(...card.lines);
  }
  const usable = lines.map((line) => line.trim()).filter((line) => line !== "");
  if (usable.length === 0) throw new Error("No YouTube or Drive links found.");
  let title = options.title?.trim() || card?.name || "";
  const build = options.build === false ? undefined : (options.note ?? "");
  const trello = card === null ? {} : { trello: card.url };
  const common = { title, channel: options.channel, person: true, ...(build === undefined ? {} : { build }), ...trello };
  let script: StartedScript;
  if (usable.length === 1 && !usable[0]!.startsWith("REUSE ")) {
    const url = usable[0]!;
    script = await api<StartedScript>("POST", `/api/writer/scripts/${driveLink(url) ? "drive" : "youtube"}`, { ...common, url });
  } else {
    if (title === "") {
      // As New script does: the first video's own title when none was given (a best effort; a check that can't answer doesn't stop the import).
      const checked = await api<{ title?: string; reuse?: boolean }[]>("POST", "/api/writer/videos/check", { lines: usable }).catch(() => []);
      title = checked.find((one) => one.reuse !== true && typeof one.title === "string" && one.title !== "")?.title ?? "Compilation";
    }
    script = await api<StartedScript>("POST", "/api/writer/scripts/compilation", { ...common, title, urls: usable, case: options.oneCase === true });
  }
  return { script, card };
}

/** The channel a Trello card says it's for, when none was named. */
export function channelFromCard(card: TrelloCardForScript | null): string | null {
  return typeof card?.channel === "string" && card.channel !== "" ? card.channel : null;
}
