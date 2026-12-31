// The team's boards, for the agents: Edit's own (POST /v1/kanban/<read|change|add>, the server's kanban.rs) and the bots
// a person talks to (bots/tools.ts). Both have the same three: `readKanban`, `changeCard`, `addCard`.
//
// Kanban (kanban.spheceo.com) is the team's own front for Trello, which keeps everything: its boards and cards go by
// Trello's short ids, and Trello tells it of every change, so what's written here shows on an open board at once. That's
// why this asks Trello itself, with the key only the relay has.
//
// A person has the boards Kanban gives them and no others: `kanban:board.all` or `kanban:board.b<board id>`, which an
// admin switches on at accounts.spheceo.com (read from the accounts' own rows in this database: an Edit sign-in carries
// only what they may do in Edit). Two workspaces are on Kanban for nobody. Comments go to Trello as the key's owner, so
// each says who wrote it at its end the way Kanban's do, and Kanban shows it as theirs.
//
// Everything named (a list, a label, a person, a checklist item) is found before anything is written, so a wrong name
// changes nothing. Nothing is ever deleted: a card put away is archived, and only a link can be taken
// off a card, never a file uploaded to it.

import { placeOf } from "@edit/types/cards";

import type { D1 } from "./db/d1";
import { isObject, json, Refused as KanbanError } from "./http";
import { ATTACHMENT, attachmentImage, coverId, listKey, previewOf, type CardFiles, type TrelloEnv } from "./trello";

export { KanbanError };

export interface On {
  env: TrelloEnv & { DB?: D1 };
  /** By their account id; `name` when their row can't say it. */
  who: { sub: string; admin: boolean; name?: string };
  send: (input: string, init: RequestInit) => Promise<Response>;
}
type Given = Record<string, unknown>;

/** Never on Kanban, for anyone (its worker/workspaces.ts): Trello workspaces by id. */
const LEFT_OUT = new Set(["68b8a733cfa3520a7f29b816", "651ee152e1c0a82a02e5b6e6"]);
const ACCESS = "An admin can give it at accounts.spheceo.com.";
/** Cards shown of each list when a whole board is read (fewer on one with hundreds), and of one list. */
const PER_LIST = 12;
const PER_LONG_LIST = 5;
const ONE_LIST = 200;

// ---- Trello ----------

const wait = (ms: number) => new Promise((done) => setTimeout(done, ms));

/** The key takes 100 calls in 10 seconds from everything of the team's, so being turned away for that is tried 3 times more. */
async function trello<T>(on: On, method: "GET" | "POST" | "PUT" | "DELETE", path: string, query: Record<string, string> = {}, body?: Given): Promise<T> {
  const { TRELLO_API_KEY: key, TRELLO_TOKEN: token } = on.env;
  if (!key || !token) throw new KanbanError(503, "Kanban isn't set up on this relay yet.");
  for (let tries = 0; ; tries++) {
    const answer = await on
      .send(`https://api.trello.com/1/${path}?${new URLSearchParams(query)}`, {
        method,
        headers: { authorization: `OAuth oauth_consumer_key="${key}", oauth_token="${token}"`, accept: "application/json", ...(body === undefined ? {} : { "content-type": "application/json" }) },
        ...(body === undefined ? {} : { body: JSON.stringify(body) }),
        signal: AbortSignal.timeout(20_000),
      })
      .catch(() => null);
    if (answer === null) throw new KanbanError(502, method === "GET" ? "Trello didn't answer. Try again in a moment." : "Trello didn't answer, so this may or may not have gone through: read the card before trying again.");
    if (answer.ok) return (await answer.json()) as T;
    const said = (await answer.text().catch(() => "")).slice(0, 200);
    if (answer.status === 429 && tries < 3) {
      await wait(Math.min(Number(answer.headers.get("retry-after")) * 1000 || 1500 * (tries + 1), 10_000));
      continue;
    }
    if (answer.status === 429) throw new KanbanError(429, "Trello is busy. Try again in a minute.");
    if (answer.status >= 500) throw new KanbanError(502, "Trello is having trouble. Try again in a moment.");
    // A bad id is a 400, one the key's account isn't on a 401.
    if (method === "GET") throw new KanbanError(404, "That isn't on Kanban: check the link.");
    console.warn(JSON.stringify({ kanban: answer.status, method, path: path.replace(/[0-9a-f]{24}/gu, ":id") }));
    throw new KanbanError(answer.status === 404 ? 404 : 400, `Trello didn't take that${said === "" ? "" : `: ${said}`}`);
  }
}

// ---- Who ----------

interface Person {
  name: string;
  sees: (board: { id: string; idOrganization?: string | null }) => boolean;
}

async function personOf(on: On): Promise<Person> {
  const row = on.env.DB === undefined ? null : await on.env.DB.prepare('SELECT "name", "email", "perms" FROM "accountPeople" WHERE "_id" = ?').bind(on.who.sub).first<{ name: string | null; email: string; perms: string }>();
  const held: unknown = row === null ? [] : JSON.parse(row.perms);
  const may = new Set(Array.isArray(held) ? held : []);
  const all = on.who.admin || may.has("accounts:admin") || (may.has("kanban:use") && may.has("kanban:board.all"));
  if (!all && !may.has("kanban:use")) throw new KanbanError(403, `You do not have permission to use Kanban. ${ACCESS}`);
  return {
    name: row?.name || on.who.name || row?.email.split("@")[0] || "Edit",
    sees: (board) => !LEFT_OUT.has(board.idOrganization ?? "") && (all || may.has(`kanban:board.b${board.id}`)),
  };
}

// ---- A board ----------

interface Board {
  id: string;
  name: string;
  shortLink: string;
  closed?: boolean;
  idOrganization?: string | null;
}
interface Named {
  id: string;
  name: string;
}
interface Label extends Named {
  color: string | null;
}
interface Member {
  id: string;
  fullName?: string | null;
  username?: string;
}
interface Around extends Board {
  lists: Named[];
  labels: Label[];
  members: Member[];
}
interface Card {
  id: string;
  name: string;
  shortLink: string;
  idList: string;
  idBoard: string;
  closed?: boolean;
  desc?: string;
  due?: string | null;
  dueComplete?: boolean;
  idLabels?: string[];
  idMembers?: string[];
}
interface Whole extends Card, CardFiles {
  board: Board;
  checklists?: { id: string; name: string; pos?: number; checkItems?: { id: string; name: string; state: string; pos?: number }[] }[];
  actions?: { date?: string; data?: { text?: string }; memberCreator?: Member | null }[];
}

const BOARD_FIELDS = "name,shortLink,closed,idOrganization";
const CARD_FIELDS = "name,shortLink,idList,idBoard,closed,due,dueComplete,idLabels,idMembers";
const AROUND = { fields: BOARD_FIELDS, lists: "open", list_fields: "name", labels: "all", label_fields: "name,color", labels_limit: "1000", members: "all", member_fields: "fullName,username" };

const boardAt = (board: Board) => `https://kanban.spheceo.com/b/${board.shortLink}`;
const cardAt = (board: Board, card: { shortLink: string }) => `${boardAt(board)}?card=${card.shortLink}`;
const calledLabel = (label: Label) => label.name.trim() || (label.color ?? "no colour");
const calledMember = (member: Member) => member.fullName || member.username || "Someone";

function allowed(person: Person, board: Board): void {
  if (board.closed === true) throw new KanbanError(404, "That board is closed.");
  if (!person.sees(board)) throw new KanbanError(403, `You do not have permission: that board isn't one of yours on Kanban. ${ACCESS}`);
}

const boardsOf = async (on: On, person: Person) => (await trello<Board[]>(on, "GET", "members/me/boards", { filter: "open", fields: BOARD_FIELDS })).filter((one) => !one.closed && person.sees(one)).sort((a, b) => a.name.localeCompare(b.name));

/** A board by its link, or by its name among the person's own. */
async function boardFor(on: On, person: Person, named: string): Promise<string> {
  const place = placeOf(named);
  if (place !== null) {
    if ("board" in place) return place.board;
    throw new KanbanError(400, "That link is a card's. Give a board's name or link.");
  }
  return oneOf("board", named, await boardsOf(on, person), (one) => one.name, "Your boards").id;
}

/** The one thing `wanted` names: its whole name (case aside), that less its emoji and marks, or the only one it's part of. */
function oneOf<T>(what: string, wanted: string, all: T[], called: (one: T) => string, theirs: string): T {
  const plain = (name: string) => listKey(name).replace(/[^\p{L}\p{N}]+/gu, "");
  const [key, bare] = [listKey(wanted), plain(wanted)];
  const tries = [(name: string) => listKey(name) === key, (name: string) => bare !== "" && plain(name) === bare, (name: string) => bare !== "" && plain(name).includes(bare)];
  for (const same of tries) {
    const found = all.filter((one) => same(called(one)));
    if (found.length === 1) return found[0];
    if (found.length > 1) throw new KanbanError(409, `More than one ${what} is called ${wanted}: ${found.map(called).join(", ")}.`);
  }
  throw new KanbanError(404, `There's no ${what} called ${wanted}. ${theirs}: ${all.map(called).join(", ") || "none"}.`);
}

// ---- What's given ----------

const said = (given: Given, key: string): string | null => (typeof given[key] === "string" && given[key].trim() !== "" ? given[key].trim() : null);
function many(given: Given, key: string): string[] {
  const value = given[key];
  return (Array.isArray(value) ? value : value === undefined || value === null ? [] : [value]).filter((one): one is string => typeof one === "string" && one.trim() !== "").map((one) => one.trim());
}
function must(given: Given, key: string): string {
  const value = said(given, key);
  if (value === null) throw new KanbanError(400, `${key} is needed.`);
  return value;
}
/** When it's due, as Trello keeps it. A day alone is its noon in UTC: that day nearly everywhere. "none" takes it off. */
function dueOf(given: Given): string | null {
  const due = said(given, "due");
  if (due === null) return null;
  if (due.toLowerCase() === "none") return "";
  const day = /^\d{4}-\d{2}-\d{2}$/u.test(due);
  const at = Date.parse(day ? `${due}T12:00:00Z` : due);
  if (!/^\d{4}-\d{2}-\d{2}/u.test(due) || Number.isNaN(at)) throw new KanbanError(400, 'due is a day like 2026-12-30, a time like 2026-12-30T17:00:00+02:00, or "none".');
  return new Date(at).toISOString();
}
function linksOf(given: Given): string[] {
  const links = many(given, "attach");
  const bad = links.find((one) => !/^https?:\/\/\S+$/iu.test(one));
  if (bad !== undefined) throw new KanbanError(400, `${bad} isn't a link.`);
  return links;
}
function cardGiven(given: Given): string {
  const link = said(given, "card");
  if (link === null) throw new KanbanError(400, "Say which card: its link on Kanban or Trello. read_kanban finds one.");
  const place = placeOf(link);
  if (place === null || !("card" in place)) throw new KanbanError(400, "card is a card's link on Kanban or Trello. read_kanban finds one.");
  return place.card;
}

// ---- Reading ----------

/** Whose comment it is: signed by Kanban (or here) with its writer's name, else by its Trello account. */
const SIGNED = /\n+— \*([^*\n]{1,120}), via Kanban\*\s*$/u;
const sign = (words: string, name: string) => `${words.trimEnd()}\n\n— *${name.replace(/[*\n\r]/gu, " ").trim().slice(0, 120)}, via Kanban*`;

function brief(board: Around, card: Card) {
  const labels = board.labels.filter((one) => card.idLabels?.includes(one.id)).map(calledLabel);
  const members = board.members.filter((one) => card.idMembers?.includes(one.id)).map(calledMember);
  return {
    card: card.name,
    link: cardAt(board, card),
    ...(labels.length === 0 ? {} : { labels }),
    ...(members.length === 0 ? {} : { members }),
    ...(card.due ? { due: card.due } : {}),
    ...(card.dueComplete === true ? { done: true } : {}),
    ...(card.closed === true ? { archived: true } : {}),
  };
}

/** An image read rechecks this card's board too. It needs no lists, actions or checklist. */
async function onBoard(on: On, person: Person, id: string, detail: boolean, previews = false): Promise<Whole> {
  const card = await trello<Whole>(on, "GET", `cards/${id}`, {
    fields: `${detail ? CARD_FIELDS + ",desc," : ""}idAttachmentCover,cover`,
    board: "true", board_fields: BOARD_FIELDS, attachments: "true", attachment_fields: previews ? "id,name,url,mimeType,isUpload,previews" : "id,name,url,mimeType,isUpload",
    ...(detail ? { checklists: "all", checklist_fields: "name,pos", actions: "commentCard", actions_limit: "30" } : {}),
  });
  allowed(person, card.board);
  return card;
}

async function open(on: On, person: Person, id: string): Promise<{ card: Whole; board: Around }> {
  const card = await onBoard(on, person, id, true);
  return { card, board: await trello<Around>(on, "GET", `boards/${card.idBoard}`, AROUND) };
}

/** Never send the team's key to a link pasted in a description or supplied by a caller. */
export async function cardPicture(on: On, given: Given, preview = false): Promise<Response> {
  const image = said(given, "image");
  if (image === null) throw new KanbanError(400, 'Give image as "cover" or an attachment id.');
  const card = await onBoard(on, await personOf(on), cardGiven({ card: given.link }), false, preview);
  const id = image === "cover" ? coverId(card) : image;
  const file = card.attachments?.find((one) => one.id === id);
  if (!file?.url) throw new KanbanError(404, "No such picture on that card. Read the card again for its attachments.");
  const belongs = (url: string) => {
    const match = ATTACHMENT.exec(url);
    return match?.[1] === card.id && match?.[2] === id;
  };
  if (!belongs(file.url) || file.isUpload === false) throw new KanbanError(400, "Only pictures uploaded to this card can be opened.");
  const small = preview && previewOf(file);
  if (small && belongs(small)) {
    // A newly uploaded file may not have its preview yet.
    try {
      return await attachmentImage(small, on.env, on.send);
    } catch (error) {
      if (!(error instanceof KanbanError)) throw error;
    }
  }
  return attachmentImage(file.url, on.env, on.send);
}

const listsOf = (card: Whole) => [...(card.checklists ?? [])].sort((a, b) => (a.pos ?? 0) - (b.pos ?? 0)).map((one) => ({ ...one, items: [...(one.checkItems ?? [])].sort((a, b) => (a.pos ?? 0) - (b.pos ?? 0)) }));

function whole(board: Around, card: Whole) {
  const checklists = listsOf(card);
  const cover = coverId(card);
  const attached = (card.attachments ?? []).map(({ id, name, url, mimeType }) => ({
    id, name, url, mimeType, in_description: card.desc?.includes("/attachments/" + id + "/") ?? false,
  }));
  return {
    ...brief(board, card),
    board: board.name,
    list: board.lists.find((one) => one.id === card.idList)?.name ?? "an archived list",
    description: card.desc ?? "",
    ...(checklists.length === 0 ? {} : { checklists: checklists.map((one) => ({ checklist: one.name, items: one.items.map((item) => ({ item: item.name, done: item.state === "complete" })) })) }),
    cover: cover === null ? null : attached.find((one) => one.id === cover) ?? { id: cover },
    attached,
    comments: (card.actions ?? []).map((one) => {
      const words = one.data?.text ?? "";
      const signed = SIGNED.exec(words);
      return { by: signed?.[1] ?? (one.memberCreator ? calledMember(one.memberCreator) : "Someone"), at: one.date, text: signed === null ? words : words.slice(0, signed.index) };
    }),
    lists_on_this_board: board.lists.map((one) => one.name),
  };
}

export async function readKanban(on: On, given: Given): Promise<Given> {
  const person = await personOf(on);
  const [link, named, list, find] = ["link", "board", "list", "find"].map((key) => said(given, key));
  const place = link === null ? null : placeOf(link);
  if (link !== null && place === null) throw new KanbanError(400, "link is a card's or a board's on Kanban or Trello.");
  if (place !== null && "card" in place) {
    const { card, board } = await open(on, person, place.card);
    return whole(board, card);
  }
  const at = place?.board ?? (named === null ? null : await boardFor(on, person, named));
  if (find !== null) return search(on, person, find, at);
  if (at === null) {
    if (list !== null) throw new KanbanError(400, "Say which board that list is on.");
    return { boards: (await boardsOf(on, person)).map((one) => ({ board: one.name, link: boardAt(one) })) };
  }
  const board = await trello<Around & { cards: Card[] }>(on, "GET", `boards/${at}`, { ...AROUND, cards: "visible", card_fields: CARD_FIELDS });
  allowed(person, board);
  const only = list === null ? null : oneOf("list", list, board.lists, (one) => one.name, `The lists on ${board.name}`);
  const most = only !== null ? ONE_LIST : board.cards.length > 200 ? PER_LONG_LIST : PER_LIST;
  return {
    board: board.name,
    link: boardAt(board),
    lists: board.lists
      .filter((one) => only === null || one.id === only.id)
      .map((one) => {
        const cards = board.cards.filter((card) => card.idList === one.id);
        return { list: one.name, total: cards.length, cards: cards.slice(0, most).map((card) => brief(board, card)), ...(cards.length > most ? { more: only === null ? "Give list to see them all." : `Only the first ${most}. Use find.` } : {}) };
      }),
    ...(only === null ? { labels: [...new Set(board.labels.map(calledLabel))], members: board.members.map(calledMember) } : {}),
  };
}

async function search(on: On, person: Person, words: string, board: string | null) {
  type Found = Card & { board: Board; list: Named };
  // Of all the key sees, so more are asked for than are shown: some are on boards that aren't this person's.
  const { cards } = await trello<{ cards: Found[] }>(on, "GET", "search", { query: words, modelTypes: "cards", partial: "true", cards_limit: "200", card_fields: CARD_FIELDS, card_board: "true", board_fields: BOARD_FIELDS, card_list: "true", ...(board === null ? {} : { idBoards: board }) });
  const seen = cards.filter((one) => one.board.closed !== true && person.sees(one.board));
  return {
    found: seen.slice(0, 25).map((one) => ({ card: one.name, link: cardAt(one.board, one), board: one.board.name, list: one.list.name, ...(one.closed === true ? { archived: true } : {}), ...(one.due ? { due: one.due } : {}) })),
    ...(seen.length > 25 ? { more: `${seen.length - 25} more. Use more words, or name the board.` } : {}),
  };
}

// ---- Changing ----------

type Step = { does: string; run: () => Promise<unknown> };

/** One after another; what stops halfway says what was done before it. */
async function carryOut(steps: Step[]): Promise<string[]> {
  const done: string[] = [];
  for (const step of steps) {
    try {
      await step.run();
    } catch (error) {
      if (!(error instanceof KanbanError) || done.length === 0) throw error;
      throw new KanbanError(error.status, `${error.message} Not done: ${step.does}. Done before that: ${done.join("; ")}.`);
    }
    done.push(step.does);
  }
  return done;
}

/** A label or member put on or taken off by itself, so one somebody else adds meanwhile stays. */
function toggle(on: On, card: string, field: "idLabels" | "idMembers", id: string, off: boolean): () => Promise<void> {
  return async () => {
    try {
      await (off ? trello(on, "DELETE", `cards/${card}/${field}/${id}`) : trello(on, "POST", `cards/${card}/${field}`, {}, { value: id }));
    } catch (error) {
      // Somebody was first: it's as asked.
      if (!(error instanceof KanbanError && /already|not on the card|not found/iu.test(error.message))) throw error;
    }
  };
}

const quoted = (name: string) => `“${name.length > 80 ? `${name.slice(0, 80)}…` : name}”`;

export async function changeCard(on: On, given: Given): Promise<Given> {
  const id = cardGiven(given);
  const [due, attach] = [dueOf(given), linksOf(given)];
  const person = await personOf(on);
  const { card, board } = await open(on, person, id);
  const steps: Step[] = [];

  const [name, to, position] = ["name", "move_to", "position"].map((key) => said(given, key));
  // Empty is one of its own: it takes the card's words off.
  const description = typeof given.description === "string" ? given.description.trim() : null;
  if (position !== null && position !== "top" && position !== "bottom") throw new KanbanError(400, "position is top or bottom.");
  const list = to === null ? null : oneOf("list", to, board.lists, (one) => one.name, `The lists on ${board.name}`);
  const moves = list !== null && list.id !== card.idList;
  const fields: Given = {
    ...(name === null ? {} : { name }),
    ...(description === null ? {} : { desc: description }),
    ...(moves ? { idList: list.id } : {}),
    ...(position !== null || moves ? { pos: position ?? "bottom" } : {}),
    ...(due === null ? {} : { due }),
    ...(typeof given.done === "boolean" ? { dueComplete: given.done } : {}),
    ...(typeof given.archive === "boolean" ? { closed: given.archive } : {}),
  };
  const words = [
    moves ? `moved to ${list.name}` : position === null ? "" : `put at the ${position} of its list`,
    name === null ? "" : `renamed ${quoted(name)}`,
    description === null ? "" : description === "" ? "description taken off" : "description changed",
    due === null ? "" : due === "" ? "due date taken off" : `due ${due}`,
    typeof given.done === "boolean" ? (given.done ? "marked done" : "marked not done") : "",
    typeof given.archive === "boolean" ? (given.archive ? "archived" : "brought back from the archive") : "",
  ].filter((one) => one !== "");
  if (Object.keys(fields).length > 0) steps.push({ does: words.join(", "), run: () => trello(on, "PUT", `cards/${card.id}`, {}, fields) });

  for (const [key, off] of [["add_labels", false], ["remove_labels", true]] as const)
    for (const wanted of many(given, key)) {
      const label = oneOf("label", wanted, off ? board.labels.filter((one) => card.idLabels?.includes(one.id)) : board.labels, calledLabel, off ? "On the card" : `The labels on ${board.name}`);
      if (off || !card.idLabels?.includes(label.id)) steps.push({ does: `label ${calledLabel(label)} ${off ? "taken off" : "added"}`, run: toggle(on, card.id, "idLabels", label.id, off) });
    }
  for (const [key, off] of [["assign", false], ["unassign", true]] as const)
    for (const wanted of many(given, key)) {
      const member = oneOf("person", wanted, off ? board.members.filter((one) => card.idMembers?.includes(one.id)) : board.members, calledMember, off ? "On the card" : `On ${board.name}`);
      if (off || !card.idMembers?.includes(member.id)) steps.push({ does: `${calledMember(member)} ${off ? "taken off" : "put on it"}`, run: toggle(on, card.id, "idMembers", member.id, off) });
    }

  const checklists = listsOf(card);
  const called = said(given, "checklist");
  const items = checklists.filter((one) => called === null || listKey(one.name) === listKey(called)).flatMap((one) => one.items);
  for (const [key, state] of [["tick", "complete"], ["untick", "incomplete"]] as const)
    for (const wanted of many(given, key)) {
      const item = oneOf("checklist item", wanted, items, (one) => one.name, "The items on the card");
      if (item.state !== state) steps.push({ does: `${key}ed ${quoted(item.name)}`, run: () => trello(on, "PUT", `cards/${card.id}/checkItem/${item.id}`, {}, { state }) });
    }
  const more = many(given, "add_items");
  if (more.length > 0) {
    // The checklist named, or the card's own; made when there's none.
    let into = (called === null ? checklists[0] : checklists.find((one) => listKey(one.name) === listKey(called)))?.id;
    if (into === undefined) steps.push({ does: `checklist ${quoted(called ?? "Checklist")} added`, run: async () => (into = (await trello<Named>(on, "POST", "checklists", {}, { idCard: card.id, name: called ?? "Checklist", pos: "bottom" })).id) });
    for (const item of more) steps.push({ does: `item ${quoted(item)} added`, run: () => trello(on, "POST", `checklists/${into}/checkItems`, {}, { name: item, pos: "bottom" }) });
  }
  const bare = (url: string) => url.replace(/\/+$/u, "");
  for (const wanted of new Set(many(given, "detach"))) {
    const found = (card.attachments ?? []).filter((one) => one.id === wanted || bare(one.url ?? "") === bare(wanted));
    if (found.length === 0) throw new KanbanError(404, `${wanted} isn't attached to the card. read_kanban has what is, under attached.`);
    // A link can be put back; an uploaded file would be gone for good.
    if (found.some((one) => one.isUpload !== false)) throw new KanbanError(400, `${wanted} is a file uploaded to the card, and only links can be taken off here. The person can delete it on the card: ${cardAt(board, card)}`);
    for (const one of found) steps.push({ does: `${one.url ?? wanted} taken off`, run: () => trello(on, "DELETE", `cards/${card.id}/attachments/${one.id}`) });
  }
  steps.push(...extras(on, person, given, card.id, attach));

  // Asked for, and so already: said as it is, not as a failure.
  if (steps.length === 0) {
    const asked = Object.keys(given).some((key) => key !== "card" && key !== "checklist");
    if (!asked) throw new KanbanError(400, "Say what to change on the card.");
  }
  const changed = await carryOut(steps);
  const now = steps.length === 0 ? card : await trello<Card>(on, "GET", `cards/${card.id}`, { fields: CARD_FIELDS });
  return { changed: changed.length === 0 ? "Nothing: it was that way already." : changed, ...brief(board, now), board: board.name, list: board.lists.find((one) => one.id === now.idList)?.name ?? null };
}

/** What a new card takes as an old one does: links on it, and a comment last. */
function extras(on: On, person: Person, given: Given, card: string, attach: string[]): Step[] {
  const comment = said(given, "comment");
  if (comment !== null && comment.length > 15_000) throw new KanbanError(400, "A comment is at most 15,000 characters.");
  return [
    ...attach.map((url): Step => ({ does: `${url} attached`, run: () => trello(on, "POST", `cards/${card}/attachments`, {}, { url }) })),
    ...(comment === null ? [] : [{ does: "comment added", run: () => trello(on, "POST", `cards/${card}/actions/comments`, {}, { text: sign(comment, person.name) }) }]),
  ];
}

export async function addCard(on: On, given: Given): Promise<Given> {
  const [named, wanted, name] = [must(given, "board"), must(given, "list"), must(given, "name")];
  const [due, attach] = [dueOf(given), linksOf(given)];
  const person = await personOf(on);
  const board = await trello<Around>(on, "GET", `boards/${await boardFor(on, person, named)}`, AROUND);
  allowed(person, board);
  const list = oneOf("list", wanted, board.lists, (one) => one.name, `The lists on ${board.name}`);
  const labels = many(given, "labels").map((one) => oneOf("label", one, board.labels, calledLabel, `The labels on ${board.name}`).id);
  const members = many(given, "assign").map((one) => oneOf("person", one, board.members, calledMember, `On ${board.name}`).id);
  const card = await trello<Card>(on, "POST", "cards", {}, { idList: list.id, name, pos: said(given, "position") === "top" ? "top" : "bottom", desc: said(given, "description") ?? "", ...(due ? { due } : {}), ...(labels.length === 0 ? {} : { idLabels: labels }), ...(members.length === 0 ? {} : { idMembers: members }) });
  const link = cardAt(board, card);
  try {
    await carryOut(extras(on, person, given, card.id, attach));
  } catch (error) {
    if (!(error instanceof KanbanError)) throw error;
    // It's there: added again, it would be there twice.
    throw new KanbanError(error.status, `The card was added (${link}), but not all of what goes on it: ${error.message}`);
  }
  return { added: true, ...brief(board, card), board: board.name, list: list.name };
}

const DOES: Record<string, (on: On, given: Given) => Promise<Given>> = { read: readKanban, change: changeCard, add: addCard };

/** `POST /v1/kanban/<read|change|add>`, for Edit's own agent: the tool's arguments in, its answer out. */
export async function kanbanRoute(on: On, does: string, request: Request): Promise<Response> {
  const run = Object.hasOwn(DOES, does) ? DOES[does] : undefined;
  if (run === undefined) return json(404, { error: "not found" });
  const given: unknown = await request.json().catch(() => null);
  if (!isObject(given)) return json(400, { error: "Send the tool's arguments as JSON." });
  try {
    if (does === "read" && "image" in given) return await cardPicture(on, given);
    return json(200, await run(on, given));
  } catch (error) {
    if (error instanceof KanbanError) return json(error.status, { error: error.message });
    throw error;
  }
}
