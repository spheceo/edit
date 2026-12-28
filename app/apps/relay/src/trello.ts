// Trello for Script mode's imports: one card by its link, or the cards
// waiting on the two lists scripts come from. The Trello key and
// token are Repack's (`TRELLO_API_KEY`, `TRELLO_TOKEN`) and never leave the
// relay. The only write is moving a card, asked by Edit when a video is done
// or by `edit card --move`.

import { json, Refused } from "./http";

export interface TrelloEnv {
  TRELLO_API_KEY?: string;
  TRELLO_TOKEN?: string;
}

export type Attachment = { id: string; name?: string; url?: string; mimeType?: string | null; isUpload?: boolean; previews?: { url?: string; width?: number }[] | null };
export interface CardFiles {
  idAttachmentCover?: string | null;
  cover?: { idAttachment?: string | null } | null;
  attachments?: Attachment[];
}

export const coverId = (card: CardFiles) => card.idAttachmentCover ?? card.cover?.idAttachment ?? null;

/** Trello's largest preview up to 1280 px fits an agent reply. */
export function previewOf(file: Attachment): string | undefined {
  return file.previews?.filter((one) => one.url && (one.width ?? 0) <= 1280).sort((a, b) => (b.width ?? 0) - (a.width ?? 0))[0]?.url;
}

/** Trello keeps the card and attachment ids in both full and preview URLs. */
export const ATTACHMENT = /^https:\/\/(?:api\.)?trello\.com\/1\/cards\/([a-f0-9]{24})\/attachments\/([a-f0-9]{24})\/(?:download\/[^/?#\\]+|previews\/[a-f0-9]{24}\/download)(?:[?#].*)?$/;
type Send = (input: string, init: RequestInit) => Promise<Response>;

/** Workers forward headers on followed redirects. Only the Trello request gets OAuth. */
export async function trelloFile(url: string, env: TrelloEnv, send: Send = fetch): Promise<Response> {
  if (!ATTACHMENT.test(url) || !ATTACHMENT.test(new URL(url).href)) throw new Refused(400, "Only a Trello card's attachments can be fetched here.");
  if (!env.TRELLO_API_KEY || !env.TRELLO_TOKEN) throw new Refused(503, "Trello is not configured on the relay yet.");
  const headers = { authorization: `OAuth oauth_consumer_key="${env.TRELLO_API_KEY}", oauth_token="${env.TRELLO_TOKEN}"` };
  const signal = AbortSignal.timeout(30_000);
  let answer = await send(url, { headers, redirect: "manual", signal }).catch(() => null);
  const location = answer?.headers.get("location");
  if (location && answer && answer.status >= 300 && answer.status < 400 && location.startsWith("https://")) {
    answer = await send(location, { redirect: "follow", signal }).catch(() => null);
  }
  if (!answer?.ok) throw new Refused(502, `Trello's file answered ${answer?.status ?? "nothing"}.`);
  return answer;
}

export async function attachmentImage(url: string, env: TrelloEnv, send?: Send): Promise<Response> {
  const answer = await trelloFile(url, env, send);
  const type = answer.headers.get("content-type") ?? "application/octet-stream";
  if (!type.startsWith("image/")) throw new Refused(415, "That attachment isn't a picture.");
  return new Response(answer.body, { status: 200, headers: { "content-type": type, "cache-control": "private, max-age=3600" } });
}

/** The Trello lists scripts come from, as Repack's workspaces name them. Only these are read. */
const TRELLO_LISTS: Record<string, { id: string; name: string }> = {
  // Raw Channels board: one case a card, footage in a Drive folder.
  raw: { id: "69eb256a4a7d292ca721520a", name: "Raw Channels · Script (Sphe)" },
  // Interrogation board: a compilation a card, its cases' links in the description.
  comp: { id: "6abfd240d4c0d819f06458e9", name: "Interrogation · Ready for script (comp)" },
};

/** Keep the attachment's label: it can carry its case number or reuse marker. */
export function attachmentLabels(items: { name?: string; url?: string }[]): string[] {
  return items.filter((item) => item.url?.startsWith("http")).map((item) => `${(item.name ?? "").replace(/[\r\n]/g, " ")} <${item.url}>`);
}

/** One card by its link's id (trello.com/c/<id>), with everything a script's links can be in: its description, attachments, checklist items and comments. */
export async function trelloCard(card: string, env: TrelloEnv): Promise<Response> {
  if (!env.TRELLO_API_KEY || !env.TRELLO_TOKEN) return json(503, { error: "Trello is not configured on the relay yet." });
  if (!/^[A-Za-z0-9]{6,32}$/.test(card)) return json(400, { error: "That isn't a Trello card link." });
  const query = new URLSearchParams({
    fields: "name,desc,url,dateLastActivity,labels,idBoard,idList",
    board: "true",
    board_fields: "name",
    list: "true",
    attachments: "true",
    attachment_fields: "name,url",
    checklists: "all",
    checklist_fields: "name",
    actions: "commentCard",
    actions_limit: "100",
    key: env.TRELLO_API_KEY,
    token: env.TRELLO_TOKEN,
  });
  const answer = await fetch(`https://api.trello.com/1/cards/${card}?${query}`, { signal: AbortSignal.timeout(20_000) }).catch(() => null);
  if (!answer) return json(502, { error: "Trello did not answer." });
  if (answer.status === 404 || answer.status === 401) return json(404, { error: "That card isn't on a board the team's Trello can read." });
  if (!answer.ok) return json(502, { error: `Trello answered ${answer.status}.` });
  type Found = {
    id: string; name: string; desc?: string; url: string; dateLastActivity?: string; idBoard?: string; idList?: string;
    board?: { name?: string }; list?: { name?: string };
    labels?: { name?: string }[]; attachments?: { name?: string; url?: string }[];
    checklists?: { checkItems?: { name?: string }[] }[];
    actions?: { data?: { text?: string } }[];
  };
  const found = (await answer.json()) as Found;
  return json(200, {
    id: found.id,
    name: found.name,
    desc: found.desc ?? "",
    url: found.url,
    activity: found.dateLastActivity ?? null,
    // Its board and list, so Edit can tell the channel it's for (#104).
    board: found.idBoard ?? null,
    boardName: found.board?.name ?? null,
    list: found.idList ?? null,
    listName: found.list?.name ?? null,
    labels: (found.labels ?? []).map((label) => label.name ?? "").filter(Boolean),
    attachmentLabels: attachmentLabels(found.attachments ?? []),
    attachments: (found.attachments ?? []).map((item) => item.url ?? "").filter((link) => link.startsWith("http")),
    checklists: (found.checklists ?? []).flatMap((list) => (list.checkItems ?? []).map((item) => item.name ?? "")).filter(Boolean),
    comments: (found.actions ?? []).map((action) => action.data?.text ?? "").filter(Boolean),
  });
}

/** The cards waiting on one of the two lists (`raw` or `comp`). */
export async function trelloCards(list: string, env: TrelloEnv): Promise<Response> {
  if (!env.TRELLO_API_KEY || !env.TRELLO_TOKEN) return json(503, { error: "Trello is not configured on the relay yet." });
  const wanted = TRELLO_LISTS[list];
  if (!wanted) return json(400, { error: `Choose a list: ${Object.keys(TRELLO_LISTS).join(" or ")}.` });
  const query = new URLSearchParams({
    fields: "name,desc,url,dateLastActivity,labels,idBoard,idList",
    board: "true",
    board_fields: "name",
    list: "true",
    attachments: "true",
    attachment_fields: "name,url",
    key: env.TRELLO_API_KEY,
    token: env.TRELLO_TOKEN,
  });
  const answer = await fetch(`https://api.trello.com/1/lists/${wanted.id}/cards?${query}`, { signal: AbortSignal.timeout(20_000) }).catch(() => null);
  if (!answer) return json(502, { error: "Trello did not answer." });
  if (!answer.ok) return json(502, { error: `Trello answered ${answer.status}.` });
  type Card = { id: string; name: string; desc?: string; url: string; dateLastActivity?: string; idBoard?: string; idList?: string; labels?: { name?: string }[]; attachments?: { name?: string; url?: string }[] };
  const cards = (await answer.json()) as Card[];
  return json(200, {
    list: wanted.name,
    cards: cards.map((card) => ({
      id: card.id,
      name: card.name,
      desc: card.desc ?? "",
      url: card.url,
      activity: card.dateLastActivity ?? null,
      board: card.idBoard ?? null,
      list: card.idList ?? wanted.id,
      listName: wanted.name,
      labels: (card.labels ?? []).map((label) => label.name ?? "").filter(Boolean),
      attachmentLabels: attachmentLabels(card.attachments ?? []),
      attachments: (card.attachments ?? []).map((item) => item.url ?? "").filter((link) => link.startsWith("http")),
    })),
  });
}

/** A list name as matching reads it: case and extra spaces aside. */
export function listKey(name: string): string {
  return name.toLowerCase().replace(/\s+/g, " ").trim();
}

/** Moves one card to the board list `list` names exactly (case aside); the team's Trello key stays here. */
export async function trelloMove(card: string, list: string, env: TrelloEnv): Promise<Response> {
  if (!env.TRELLO_API_KEY || !env.TRELLO_TOKEN) return json(503, { error: "Trello is not configured on the relay yet." });
  if (!/^[A-Za-z0-9]{6,32}$/.test(card)) return json(400, { error: "That isn't a Trello card link." });
  const wanted = listKey(list);
  if (wanted === "") return json(400, { error: "Name the list to move it to." });
  const auth = new URLSearchParams({ key: env.TRELLO_API_KEY, token: env.TRELLO_TOKEN });
  const first = await fetch(`https://api.trello.com/1/cards/${card}?fields=name,url,idBoard,idList&board=true&board_fields=name&${auth}`, { signal: AbortSignal.timeout(20_000) }).catch(() => null);
  if (!first) return json(502, { error: "Trello did not answer." });
  if (first.status === 404 || first.status === 401) return json(404, { error: "That card isn't on a board the team's Trello can read." });
  if (!first.ok) return json(502, { error: `Trello answered ${first.status}.` });
  const found = (await first.json()) as { id: string; name: string; url: string; idBoard?: string; board?: { name?: string } };
  if (!found.idBoard) return json(502, { error: "Trello didn't say the card's board." });
  const listsAnswer = await fetch(`https://api.trello.com/1/boards/${found.idBoard}/lists?fields=name&${auth}`, { signal: AbortSignal.timeout(20_000) }).catch(() => null);
  if (!listsAnswer) return json(502, { error: "Trello did not answer." });
  if (!listsAnswer.ok) return json(502, { error: `Trello answered ${listsAnswer.status}.` });
  const lists = (await listsAnswer.json()) as { id: string; name: string }[];
  const matches = lists.filter((one) => listKey(one.name) === wanted);
  if (matches.length === 0) return json(404, { error: `${found.board?.name ?? "That board"} has no list called ${list}.`, lists: lists.map((one) => one.name) });
  if (matches.length > 1) return json(409, { error: `${found.board?.name ?? "That board"} has more than one list called ${list}.` });
  const to = matches[0]!;
  const move = await fetch(`https://api.trello.com/1/cards/${found.id}?idList=${encodeURIComponent(to.id)}&${auth}`, { method: "PUT", signal: AbortSignal.timeout(20_000) }).catch(() => null);
  if (!move) return json(502, { error: "Trello did not answer." });
  if (!move.ok) return json(502, { error: `Trello answered ${move.status}.` });
  return json(200, { id: found.id, name: found.name, url: found.url, board: found.idBoard, boardName: found.board?.name ?? null, list: to.id, listName: to.name });
}
