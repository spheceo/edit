// The team's boards for the agents (apps/relay/src/kanban.ts): which boards a person has, what's found and refused, and
// what's written to Trello, against a Trello kept in memory.

import { afterAll, beforeAll, beforeEach, describe, expect, it } from "vitest";
import { cardLink, isCard, placeOf } from "@edit/types/cards";

import { limitedBytes } from "../../../relay/src/http";
import { local, type Local } from "../../../relay/src/db/local";
import { addCard, changeCard, kanbanRoute, readKanban, type On } from "../../../relay/src/kanban";
import { hasImportLinks } from "./import-input";

type Json = any; // Trello's rows and the tools' answers, asserted on.

const id = (n: number) => n.toString(16).padStart(24, "0");
const [CASES, OTHER, LEFT] = [id(1), id(2), id(3)];
const LINK = "https://kanban.spheceo.com/b/BoArD001/a-board?card=CaRd0001";

let d1: Local;
let trello: { boards: Json[]; lists: Json[]; cards: Json[] };
let wrote: { method: string; path: string; body: Json }[];
let refuse: ((method: string, path: string) => Response | null) | null;

const as = (sub: string, admin = false): On => ({ env: { TRELLO_API_KEY: "the-key", TRELLO_TOKEN: "the-token", DB: d1.db }, who: { sub, admin }, send });

async function send(input: string, init: RequestInit): Promise<Response> {
  const url = new URL(input);
  const [method, path] = [init.method ?? "GET", url.pathname.slice(3)];
  expect(url.host).toBe("api.trello.com");
  // The key goes in a header, never an address.
  expect(input).not.toContain("the-key");
  expect(new Headers(init.headers).get("authorization")).toContain("the-key");
  const refused = refuse?.(method, path) ?? null;
  if (refused !== null) return refused;
  const [kind, key, field] = path.split("/");
  const boardOf = (given: string) => trello.boards.find((one) => one.id === given || one.shortLink === given);
  const cardOf = (given: string) => trello.cards.find((one) => one.id === given || one.shortLink === given);
  if (method !== "GET") {
    const body = typeof init.body === "string" ? JSON.parse(init.body) : undefined;
    wrote.push({ method, path, body });
    if (method === "POST" && path === "cards") {
      const made = { id: id(99), shortLink: "NeW00001", idBoard: trello.lists.find((one) => one.id === body.idList).idBoard, idLabels: [], idMembers: [], ...body };
      trello.cards.push(made);
      return Response.json(made);
    }
    if (method === "PUT" && kind === "cards" && field === undefined) Object.assign(cardOf(key), body);
    if (method === "POST" && field === "idLabels") cardOf(key).idLabels.push(body.value);
    return Response.json({ id: id(98) });
  }
  if (path === "members/me/boards") return Response.json(trello.boards);
  if (path === "search") return Response.json({ cards: trello.cards.filter((one) => one.name.toLowerCase().includes(url.searchParams.get("query"))).map((one) => ({ ...one, board: Object.fromEntries(["id", ...(url.searchParams.get("board_fields") ?? "name").split(",")].map((key) => [key, boardOf(one.idBoard)[key]])), list: trello.lists.find((list) => list.id === one.idList) })) });
  if (kind === "boards") {
    const board = boardOf(key);
    if (board === undefined) return new Response("invalid id", { status: 400 });
    return Response.json({ ...board, lists: trello.lists.filter((one) => one.idBoard === board.id), cards: trello.cards.filter((one) => one.idBoard === board.id && !one.closed), labels: [{ id: id(30), name: "Urgent", color: "red" }, { id: id(31), name: "", color: "green" }], members: [{ id: id(40), fullName: "Ada Example" }, { id: id(41), fullName: "Grace Example" }] });
  }
  const card = cardOf(key);
  return card === undefined ? new Response("not found", { status: 404 }) : Response.json({ ...card, board: boardOf(card.idBoard) });
}

beforeAll(async () => {
  d1 = await local();
  const people: [string, string | null, string[]][] = [
    ["cases", "Ada Example", ["edit:use", "kanban:use", `kanban:board.b${CASES}`]],
    ["every", "Grace Example", ["kanban:use", "kanban:board.all"]],
    ["none", null, ["edit:use"]],
    ["left", null, [`kanban:board.b${CASES}`]],
  ];
  for (const [sub, name, perms] of people) {
    await d1.db.prepare('INSERT INTO "accountPeople" ("_id", "_creationTime", "email", "emailKey", "name", "perms", "epoch", "addedAt", "apps") VALUES (?, 1, ?, ?, ?, ?, 0, 1, ?)').bind(sub, `${sub}@example.com`, `${sub}@example.com`, name, JSON.stringify(perms), "{}").run();
  }
}, 60_000);
afterAll(() => d1.dispose());

beforeEach(() => {
  wrote = [];
  refuse = null;
  trello = {
    boards: [
      { id: CASES, name: "Cases", shortLink: "BoArD001", closed: false, idOrganization: id(7) },
      { id: OTHER, name: "Another board", shortLink: "BoArD002", closed: false, idOrganization: id(7) },
      { id: LEFT, name: "Elsewhere", shortLink: "BoArD003", closed: false, idOrganization: "68b8a733cfa3520a7f29b816" },
    ],
    lists: [
      { id: id(10), name: "Ready for script", idBoard: CASES },
      { id: id(11), name: "✅ In review", idBoard: CASES },
      { id: id(12), name: "Done", idBoard: CASES },
      { id: id(13), name: "Ideas", idBoard: OTHER },
    ],
    cards: [
      {
        id: id(20), shortLink: "CaRd0001", name: "A first case", idBoard: CASES, idList: id(10), desc: "https://youtu.be/dQw4w9WgXcQ", idLabels: [id(30)], idMembers: [], due: null, dueComplete: false,
        checklists: [{ id: id(50), name: "To do", checkItems: [{ id: id(51), name: "Find the footage", state: "incomplete", pos: 1 }, { id: id(52), name: "Write it", state: "complete", pos: 2 }] }],
        attachments: [], actions: [{ date: "2026-12-26T10:00:00Z", data: { text: "Looks good\n\n— *Ada Example, via Kanban*" }, memberCreator: { id: id(41), fullName: "The key's owner" } }],
      },
      { id: id(21), shortLink: "CaRd0002", name: "Another case", idBoard: OTHER, idList: id(13), idLabels: [], idMembers: [] },
    ],
  };
});

describe("a card's or a board's link", () => {
  it("is the same card on Kanban as on Trello", () => {
    for (const link of [LINK, "kanban.spheceo.com/b/BoArD001?view=all&card=CaRd0001#x", "https://trello.com/c/CaRd0001/12-a-case", " https://www.trello.com/c/CaRd0001 "]) expect(placeOf(link), link).toEqual({ card: "CaRd0001" });
    for (const link of ["https://kanban.spheceo.com/b/BoArD001/a-board", "https://trello.com/b/BoArD001/a-board"]) expect(placeOf(link), link).toEqual({ board: "BoArD001" });
    for (const link of ["https://kanban.spheceo.com/", "https://evil.test/kanban.spheceo.com/b/BoArD001?card=CaRd0001", "https://trello.com/u/somebody", "CaRd0001"]) expect(placeOf(link), link).toBeNull();
    expect(isCard(cardLink("CaRd0001"))).toBe(true);
  });

  it("is a source when it's pasted, and a board's isn't", () => {
    expect(hasImportLinks(`the new one ${LINK}`)).toBe(true);
    expect(hasImportLinks("[A case](https://trello.com/c/CaRd0001/12-a-case)")).toBe(true);
    expect(hasImportLinks("https://kanban.spheceo.com/b/BoArD001/a-board")).toBe(false);
    expect(hasImportLinks("A case called Kanban")).toBe(false);
  });
});

describe("reading", () => {
  it("cancels an oversized image with or without a content length, and keeps a split image at the limit", async () => {
    for (const declared of [false, true]) {
      let cancelled = false;
      const body = new ReadableStream({ pull(controller) { controller.enqueue(Uint8Array.of(1, 2)); }, cancel() { cancelled = true; } });
      const response = new Response(body, { headers: declared ? { "content-length": "99" } : undefined });
      expect(await limitedBytes(response, 3)).toBeNull();
      expect(cancelled).toBe(true);
    }
    const split = new ReadableStream({ start(controller) {
      controller.enqueue(Uint8Array.of(1, 2));
      controller.enqueue(Uint8Array.of(3));
      controller.close();
    } });
    expect(await limitedBytes(new Response(split), 3)).toEqual(Uint8Array.of(1, 2, 3).buffer);
  });

  it("lists the boards a person has on Kanban, and nobody's from a workspace left out", async () => {
    const names = async (on: On) => ((await readKanban(on, {})).boards as Json[]).map((one) => one.board);
    expect(await names(as("cases"))).toEqual(["Cases"]);
    expect(await names(as("every"))).toEqual(["Another board", "Cases"]);
    expect(await names(as("nobody-here", true))).toEqual(["Another board", "Cases"]);
    await expect(readKanban(as("none"), {})).rejects.toThrow("You do not have permission to use Kanban");
    // A board without the site itself is no way in, there or here.
    await expect(readKanban(as("left"), {})).rejects.toThrow("You do not have permission to use Kanban");
  });

  it("says where a card is, what's on it and where it can go", async () => {
    expect(await readKanban(as("cases"), { link: LINK })).toMatchObject({
      card: "A first case", link: "https://kanban.spheceo.com/b/BoArD001?card=CaRd0001", board: "Cases", list: "Ready for script", labels: ["Urgent"],
      checklists: [{ checklist: "To do", items: [{ item: "Find the footage", done: false }, { item: "Write it", done: true }] }],
      comments: [{ by: "Ada Example", text: "Looks good" }],
      lists_on_this_board: ["Ready for script", "✅ In review", "Done"],
    });
  });

  it("identifies the cover and pictures in the description without downloading them", async () => {
    const link = (n: number) => "https://trello.com/1/cards/" + id(20) + "/attachments/" + id(n) + "/download/thumb.png";
    const cover = { id: id(70), name: "New", url: link(70) };
    const other = { id: id(71), name: "First", url: link(71) };
    const card = trello.cards[0];
    expect((await readKanban(as("cases"), { link: LINK })).cover).toBeNull();
    Object.assign(card, { idAttachmentCover: cover.id, desc: "Earlier ![thumb](" + other.url + ")", attachments: [other, cover] });
    const requests: URL[] = [];
    const on: On = { ...as("cases"), send: (input, init) => { requests.push(new URL(input)); return send(input, init); } };
    expect(await readKanban(on, { link: LINK })).toMatchObject({ cover, attached: [{ ...other, in_description: true }, { ...cover, in_description: false }] });
    expect(requests).toHaveLength(2);
    expect(requests[0].searchParams.get("fields")?.split(",")).toContain("idAttachmentCover");
    expect(requests[0].searchParams.get("attachment_fields")?.split(",")).toContain("id");
    card.idAttachmentCover = null;
    card.cover = { idAttachment: other.id };
    expect((await readKanban(on, { link: LINK })).cover).toMatchObject(other);
  });

  it("serves only a picture on the requested card, with fresh board permission and no credentials on redirected requests", async () => {
    const card = trello.cards[0];
    const picture = (n: number, cardId = card.id) => ({ id: id(n), url: "https://trello.com/1/cards/" + cardId + "/attachments/" + id(n) + "/download/frame.jpg" });
    const cover = picture(81), other = picture(82);
    Object.assign(card, { idAttachmentCover: cover.id, attachments: [cover, other, picture(83, id(21)), { ...picture(84), url: "https://outside.test/" }, { ...picture(85), url: cover.url }] });
    const fetched: string[] = [];
    const on: On = { ...as("cases"), send: async (input, init) => {
      if (!input.includes("/attachments/") && !input.startsWith("https://storage.test/")) return send(input, init);
      fetched.push(input);
      if (input === "https://storage.test/cover") {
        expect(new Headers(init.headers).has("authorization")).toBe(false);
        return new Response(new Uint8Array([7, 8, 9]), { headers: { "content-type": "image/jpeg" } });
      }
      expect(init.redirect).toBe("manual");
      expect(new Headers(init.headers).get("authorization")).toContain("the-key");
      if (input === other.url) return new Response("not an image", { headers: { "content-type": "text/html" } });
      return Response.redirect("https://storage.test/cover");
    } };
    const ask = (image: string, link = LINK) => kanbanRoute(on, "read", new Request("https://relay", { method: "POST", body: JSON.stringify({ link, image }) }));
    const read = await ask("cover");
    expect(read).toBeInstanceOf(Response);
    expect(read.headers.get("content-type")).toBe("image/jpeg");
    expect(read.headers.get("cache-control")).toContain("private");
    expect([...new Uint8Array(await read.arrayBuffer())]).toEqual([7, 8, 9]);
    expect((await ask(other.id)).status).toBe(415);
    expect((await ask(cover.id)).status).toBe(200);
    const count = fetched.length;
    for (const invalid of [id(83), id(84), id(85), id(86), other.url, "../", ""]) expect((await ask(invalid)).status).toBeGreaterThanOrEqual(400);
    expect((await ask("cover", "https://trello.com/b/BoArD001")).status).toBe(400);
    card.idAttachmentCover = null;
    expect((await ask("cover")).status).toBe(404);
    card.idBoard = OTHER;
    expect((await ask(cover.id)).status).toBe(403);
    expect(fetched).toHaveLength(count);
  });

  it("keeps a card, a board and a search to the person's own boards", async () => {
    await expect(readKanban(as("cases"), { link: cardLink("CaRd0002") })).rejects.toThrow("isn't one of yours");
    await expect(readKanban(as("cases"), { link: "https://trello.com/b/BoArD002" })).rejects.toThrow("isn't one of yours");
    await expect(readKanban(as("every"), { link: "https://trello.com/b/BoArD003" })).rejects.toThrow("isn't one of yours");
    await expect(changeCard(as("cases"), { card: cardLink("CaRd0002"), comment: "hi" })).rejects.toThrow("isn't one of yours");
    await expect(addCard(as("cases"), { board: "https://trello.com/b/BoArD002", list: "Ideas", name: "x" })).rejects.toThrow("isn't one of yours");
    expect(wrote).toEqual([]);
    expect(((await readKanban(as("cases"), { find: "case" })).found as Json[]).map((one) => one.card)).toEqual(["A first case"]);
    expect(((await readKanban(as("every"), { find: "case" })).found as Json[]).map((one) => [one.link, one.list])).toEqual([["https://kanban.spheceo.com/b/BoArD001?card=CaRd0001", "Ready for script"], ["https://kanban.spheceo.com/b/BoArD002?card=CaRd0002", "Ideas"]]);
  });

  it("reads a board by name, whole or one list of it", async () => {
    const board = await readKanban(as("cases"), { board: "cases" });
    expect((board.lists as Json[]).map((one) => [one.list, one.total])).toEqual([["Ready for script", 1], ["✅ In review", 0], ["Done", 0]]);
    expect(board.labels).toEqual(["Urgent", "green"]);
    for (let n = 0; n < 20; n++) trello.cards.push({ id: id(200 + n), shortLink: `LoNg00${n}`, name: `Case ${n}`, idBoard: CASES, idList: id(12) });
    const lists = (await readKanban(as("cases"), { board: "cases" })).lists as Json[];
    expect([lists[2].total, lists[2].cards.length, lists[2].more]).toEqual([20, 12, "Give list to see them all."]);
    const [done] = (await readKanban(as("cases"), { board: "cases", list: "done" })).lists as Json[];
    expect(done.cards).toHaveLength(20);
    await expect(readKanban(as("cases"), { board: "Nothing" })).rejects.toThrow("There's no board called Nothing. Your boards: Cases.");
  });
});

describe("changing a card", () => {
  it("moves it to the list named, whatever its emoji and capitals", async () => {
    expect(await changeCard(as("cases"), { card: LINK, move_to: "in review" })).toMatchObject({ changed: ["moved to ✅ In review"], list: "✅ In review" });
    expect(wrote).toEqual([{ method: "PUT", path: `cards/${id(20)}`, body: { idList: id(11), pos: "bottom" } }]);
    // Asked for again, it's there: nothing is written and nothing fails.
    expect((await changeCard(as("cases"), { card: LINK, move_to: "In review" })).changed).toContain("Nothing");
    expect(wrote).toHaveLength(1);
  });

  it("does all that's asked, a comment signed as Kanban signs it", async () => {
    const answer = await changeCard(as("cases"), { card: LINK, add_labels: ["green"], remove_labels: ["urgent"], assign: ["grace"], due: "2026-12-30", done: true, tick: ["footage"], untick: ["write it"], add_items: ["Send it"], attach: ["https://example.com/a"], comment: "On it" });
    expect(answer.changed).toHaveLength(9);
    expect(wrote.map((one) => [one.method, one.path, one.body])).toEqual([
      ["PUT", `cards/${id(20)}`, { due: "2026-12-30T12:00:00.000Z", dueComplete: true }],
      ["POST", `cards/${id(20)}/idLabels`, { value: id(31) }],
      ["DELETE", `cards/${id(20)}/idLabels/${id(30)}`, undefined],
      ["POST", `cards/${id(20)}/idMembers`, { value: id(41) }],
      ["PUT", `cards/${id(20)}/checkItem/${id(51)}`, { state: "complete" }],
      ["PUT", `cards/${id(20)}/checkItem/${id(52)}`, { state: "incomplete" }],
      ["POST", `checklists/${id(50)}/checkItems`, { name: "Send it", pos: "bottom" }],
      ["POST", `cards/${id(20)}/attachments`, { url: "https://example.com/a" }],
      ["POST", `cards/${id(20)}/actions/comments`, { text: "On it\n\n— *Ada Example, via Kanban*" }],
    ]);
  });

  // A link attached by mistake had to be taken off by hand (#324).
  it("takes a link off by its address or id, and never an uploaded file", async () => {
    const card = trello.cards[0];
    Object.assign(card, { attachments: [{ id: id(70), url: "https://example.com/a", isUpload: false }, { id: id(71), url: "https://example.com/b", isUpload: false }, { id: id(72), url: "https://trello.com/1/cards/x/final.png", isUpload: true }] });
    expect((await changeCard(as("cases"), { card: LINK, detach: ["https://example.com/a/", id(71)] })).changed).toEqual(["https://example.com/a taken off", "https://example.com/b taken off"]);
    const gone = [id(70), id(71)].map((one) => ({ method: "DELETE", path: `cards/${id(20)}/attachments/${one}`, body: undefined }));
    expect(wrote).toEqual(gone);
    await expect(changeCard(as("cases"), { card: LINK, comment: "hi", detach: [id(72)] })).rejects.toThrow("only links can be taken off");
    await expect(changeCard(as("cases"), { card: LINK, comment: "hi", detach: ["https://example.com/c"] })).rejects.toThrow("isn't attached");
    expect(wrote).toEqual(gone);
  });

  it("takes the description off when it's given empty, and leaves it alone when it isn't given", async () => {
    expect((await changeCard(as("cases"), { card: LINK, description: "" })).changed).toEqual(["description taken off"]);
    await changeCard(as("cases"), { card: LINK, done: true });
    expect(wrote.map((one) => one.body)).toEqual([{ desc: "" }, { dueComplete: true }]);
  });

  it("changes nothing when any of it can't be found", async () => {
    await expect(changeCard(as("cases"), { card: LINK, comment: "hi", move_to: "Published" })).rejects.toThrow("There's no list called Published. The lists on Cases: Ready for script, ✅ In review, Done.");
    await expect(changeCard(as("cases"), { card: LINK, comment: "hi", tick: ["Fly"] })).rejects.toThrow("no checklist item called Fly");
    await expect(changeCard(as("cases"), { card: LINK, comment: "hi", due: "next week" })).rejects.toThrow("due is a day");
    await expect(changeCard(as("cases"), { card: LINK })).rejects.toThrow("Say what to change");
    await expect(changeCard(as("cases"), { card: "https://kanban.spheceo.com/b/BoArD001", comment: "hi" })).rejects.toThrow("card is a card's link");
    expect(wrote).toEqual([]);
  });

  it("says what was done when Trello stops halfway", async () => {
    refuse = (method, path) => (method === "POST" && path.endsWith("/comments") ? new Response("no", { status: 500 }) : null);
    await expect(changeCard(as("cases"), { card: LINK, move_to: "Done", comment: "hi" })).rejects.toThrow("Not done: comment added. Done before that: moved to Done.");
  });

  it("waits and asks again when the key has been used too much", async () => {
    let turned = 0;
    refuse = () => (turned++ === 0 ? new Response("slow down", { status: 429, headers: { "retry-after": "0.01" } }) : null);
    expect(await readKanban(as("cases"), { link: LINK })).toMatchObject({ list: "Ready for script" });
  });
});

describe("adding a card", () => {
  it("puts it on the list named, with what goes on it", async () => {
    expect(await addCard(as("cases"), { board: "Cases", list: "ready for script", name: "A new case", labels: ["urgent"], comment: "From the chat" })).toMatchObject({ added: true, link: "https://kanban.spheceo.com/b/BoArD001?card=NeW00001", list: "Ready for script" });
    expect(wrote[0]).toEqual({ method: "POST", path: "cards", body: { idList: id(10), name: "A new case", pos: "bottom", desc: "", idLabels: [id(30)] } });
    expect(wrote[1].path).toBe(`cards/${id(99)}/actions/comments`);
  });

  it("answers Edit's own agent over the relay, refusals in words", async () => {
    const ask = async (does: string, given: Json) => {
      const answer = await kanbanRoute(as("cases"), does, new Request("https://relay", { method: "POST", body: JSON.stringify(given) }));
      return { status: answer.status, body: await answer.json() };
    };
    expect(await ask("read", { link: LINK })).toMatchObject({ status: 200, body: { list: "Ready for script" } });
    expect(await ask("add", { board: "Cases", list: "Ideas", name: "x" })).toMatchObject({ status: 404, body: { error: expect.stringContaining("no list called Ideas") } });
    expect((await ask("toString", {})).status).toBe(404);
  });
});
