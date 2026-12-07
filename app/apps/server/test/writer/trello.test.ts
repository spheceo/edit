import { afterEach, expect, test } from "bun:test";
import * as fs from "node:fs";
import * as os from "node:os";
import { join } from "node:path";

import { useChannelsForTests, type Channel } from "../../src/channels.ts";
import { compilationLines } from "../../src/writer/imports.ts";
import { cardId, cardLinks, caseLinks, channelOfCard, compilationLinks, line, linksIn, parse, pastedCard, rememberTrelloChannel, useMemoryHome } from "../../src/writer/trello.ts";

test("numbered cases and the canonical round trip keep shared recordings and time hints", () => {
  const found = compilationLinks("Case 1: [A](https://youtu.be/aaaaaaaaaaa?t=10)\nCase 2: https://youtu.be/aaaaaaaaaaa?t=120\nCase 3: https://youtu.be/aaaaaaaaaaa?t=120");
  expect(found.length).toBe(3);
  const [urls, reuses] = compilationLines(found.map(line));
  expect(urls).toEqual(found.map((one) => one.url));
  expect(reuses).toEqual([]);
});

test("attachment cases fill their numbered slot, and references never become cases", () => {
  const desc = "Case 1: https://youtu.be/aaaaaaaaaaa\nCase 3 (reuse): https://docs.google.com/document/d/1docdocdocdocdoc/edit\nFootage: https://youtu.be/ccccccccccc";
  const more = ["Case 2 <https://youtu.be/aaaaaaaaaaa>", "Case 3 (reuse) <https://docs.google.com/document/d/1docdocdocdocdoc/edit>", "Thumbnail <https://youtu.be/ddddddddddd>", "https://youtu.be/ddddddddddd"];
  // The same video in two cases is one source, imported once (Sphe, Nov 18).
  expect(cardLinks(desc, more).map(line)).toEqual(["https://youtu.be/aaaaaaaaaaa", "REUSE https://docs.google.com/document/d/1docdocdocdocdoc/edit"]);
  expect(compilationLinks(desc).length).toBe(2);
  expect(compilationLinks("Case 1:\nFootage: https://youtu.be/aaaaaaaaaaa\nCase 2: https://youtu.be/bbbbbbbbbbb").length).toBe(2);
  const duplicate = cardLinks("Case 1: https://youtu.be/aaaaaaaaaaa", ["Case 1 (reuse) <https://youtu.be/aaaaaaaaaaa>"]);
  expect(duplicate.length).toBe(1);
  expect(duplicate[0]!.reuse).toBe(true);
});

test("a Drive folder is kept from description labels and attachments", () => {
  const desc = "Case 1: [751) Teacher - Google Drive](https://drive.google.com/drive/folders/1folderfolderfolder)\nCase 2: [Special Ed Teacher](https://youtu.be/aaaaaaaaaaa)\nCase 3 (reuse): [Interrogation: Principal](https://docs.google.com/document/d/1docdocdocdocdoc/edit)\nCase 4: [Substitute Teacher](https://youtu.be/bbbbbbbbbbb)";
  const card = { name: "Predator Teacher", desc, attachments: ["https://drive.google.com/drive/folders/1folderfolderfolder?usp=sharing", "https://drive.google.com/file/d/1additionalvideo/view"], attachmentLabels: ["Case 5 (reuse) <https://drive.google.com/file/d/1additionalvideo/view>"] };
  const list = parse(card, true, [])!;
  const pasted = pastedCard(card, "card1234", "https://trello.com/c/card1234", []);
  expect(list.lines).toEqual(pasted.lines);
  expect(pasted.kind).toBe("compilation");
  expect(cardLinks(desc, ["Case 5 (reuse) <https://drive.google.com/file/d/1additionalvideo/view>"]).length).toBe(5);
  expect([list.lines.length, list.videos, list.reuses]).toEqual([5, 3, 2]);
  expect(list.lines[0]).toContain("folders/");
  expect(list.lines[2]!.startsWith("REUSE https://docs")).toBe(true);
  expect(list.lines[4]!.startsWith("REUSE https://drive")).toBe(true);
});

test("an inline reuse doesn't leak into the next numbered case", () => {
  const links = linksIn("Reused:\nCase 1 (reuse): https://youtu.be/aaaaaaaaaaa\nCase 2: https://youtu.be/bbbbbbbbbbb\nCase 3:\nhttps://drive.google.com/drive/folders/1folderfolderfolder");
  expect(links.map((one) => one.reuse)).toEqual([true, false, false]);
});

test("card ids from links", () => {
  expect(cardId("https://trello.com/c/fCTopHe2/999-cop-reports-dead-body")).toBe("fCTopHe2");
  expect(cardId("trello.com/c/fCTopHe2")).toBe("fCTopHe2");
  expect(cardId("https://trello.com/b/abc/board")).toBeNull();
});

test("a compilation card reads as Repack reads it", () => {
  const desc = "Thumb:\nsomething https://www.youtube.com/watch?v=thumb0000a\n\nCase 1:\nhttps://www.youtube.com/watch?v=aaaaaaaaaaa\ncase 2 - Reuse:\n\nhttps://youtu.be/bbbbbbbbbbb?t=40\n**CASE #3**\n[https://drive.google.com/file/d/1abcdefghijklmnop/view](https://drive.google.com/file/d/1abcdefghijklmnop/view \"‌\")\nCase 4: the old bodycam script https://docs.google.com/document/d/1docdocdocdocdocdoc/edit\n## Notes\nhttps://www.youtube.com/watch?v=notes000000";
  expect(compilationLinks(desc)).toEqual([
    { url: "https://www.youtube.com/watch?v=aaaaaaaaaaa", reuse: false, earlier: null },
    { url: "https://youtu.be/bbbbbbbbbbb?t=40", reuse: true, earlier: null },
    { url: "https://drive.google.com/file/d/1abcdefghijklmnop/view", reuse: false, earlier: null },
    { url: "https://docs.google.com/document/d/1docdocdocdocdocdoc/edit", reuse: true, earlier: null },
  ]);
});

test("a reused heading covers its cases and their earlier cards", () => {
  // Card 996, as Trello gives it: three reused cases, each with the earlier compilation it was in.
  const desc = "Cases:\n\n‌\n\nOfficers Traumatized By What These Parents Did To Their Kids:\n\n[Parents Keep 2y/o Trapped](https://www.youtube.com/watch?v=UxAuydwwtbQ \"‌\")\n\n[Police Rescue Child](https://www.youtube.com/watch?v=uJlVqE3UWjY \"‌\")\n\n‌\n\nReused:\n\n[Police RESCUE 5 Kids](https://www.youtube.com/watch?v=5cN67V8lkeE \"‌\")\n\n[https://trello.com/c/U0FrQAUk](https://trello.com/c/U0FrQAUk \"smartCard-inline\")    (Case 4)\n\n‌\n\n[DCF Steps In](https://www.youtube.com/watch?v=pWoE9YSIxMw \"‌\")\n\n[https://trello.com/c/FsehmKPF](https://trello.com/c/FsehmKPF \"smartCard-inline\")    (Case 2)\n";
  expect(compilationLinks(desc).map(line)).toEqual([
    "https://www.youtube.com/watch?v=UxAuydwwtbQ",
    "https://www.youtube.com/watch?v=uJlVqE3UWjY",
    "REUSE https://www.youtube.com/watch?v=5cN67V8lkeE https://trello.com/c/U0FrQAUk case 4",
    "REUSE https://www.youtube.com/watch?v=pWoE9YSIxMw https://trello.com/c/FsehmKPF case 2",
  ]);
  // Card 938's way: the earlier card on the reused video's own line.
  const other = "Cases:\n\n1. [**A**](https://www.youtube.com/watch?v=J572aDTcZdE \"‌\")\n2. [**B**](https://www.youtube.com/watch?v=pWoE9YSIxMw \"‌\")\n\n**Reuse:**\n\n1. [**C**](https://www.youtube.com/watch?v=U0MFeMW3R8s \"‌\") [https://trello.com/c/bAmtOq5N/615-when-good-cops](https://trello.com/c/bAmtOq5N/615-when-good-cops \"smartCard-inline\")  **case 2**";
  const lines = compilationLinks(other).map(line);
  expect(lines.at(-1)).toBe("REUSE https://www.youtube.com/watch?v=U0MFeMW3R8s https://trello.com/c/bAmtOq5N case 2");
  expect(lines.length).toBe(3);
});

test("a card without cases gives every link", () => {
  expect(compilationLinks("https://www.youtube.com/watch?v=aaaaaaaaaaa\nREUSE https://www.youtube.com/watch?v=bbbbbbbbbbb").map((one) => one.reuse)).toEqual([false, true]);
});

test("a case card reads as Repack reads it", () => {
  const desc = "Footage: https://drive.google.com/file/d/1filefilefilefile/view\nFolder https://drive.google.com/drive/folders/1folderfolderfolder?usp=sharing\nhttps://www.youtube.com/watch?v=x https://www.wsbtv.com/news/local/story-123/.";
  expect(caseLinks(desc, [])).toEqual(["https://drive.google.com/drive/folders/1folderfolderfolder", "https://www.wsbtv.com/news/local/story-123/"]);
});

test("mixed labelled sources keep the case order and reuse associations", () => {
  const lines = [
    "Case 1: [751) Teacher - Google Drive](https://drive.google.com/drive/folders/1folderfolderfolder)",
    "Case 2: [Special Ed Teacher](https://youtu.be/aaaaaaaaaaa)",
    "Case 3 (reuse): [Interrogation: Principal](https://docs.google.com/document/d/1docdocdocdocdoc/edit)",
    "Case 4: [Substitute Teacher](https://youtu.be/bbbbbbbbbbb)",
    "Case 5: https://youtu.be/ccccccccccc [reuse]",
  ];
  const [urls, reused] = compilationLines(lines);
  expect(urls).toEqual(["https://drive.google.com/drive/folders/1folderfolderfolder", "https://youtu.be/aaaaaaaaaaa", "https://youtu.be/bbbbbbbbbbb"]);
  expect(reused.map((one) => one.after)).toEqual([2, 3]);
  expect(reused[0]!.url).toContain("docs.google.com");
  const [again, reuses] = compilationLines(linksIn(lines.join("\n")).map(line));
  expect(again).toEqual(urls);
  expect(reuses).toEqual(reused);
});

test("a new case and a script are enough, and invalid sources aren't dropped", () => {
  const given = ["https://youtu.be/aaaaaaaaaaa https://docs.google.com/document/d/1docdocdocdocdoc/edit"];
  const [urls, reuses] = compilationLines(given);
  expect([urls.length, reuses.length, reuses[0]!.after]).toEqual([1, 1, 1]);
  expect(() => compilationLines([given[0]!, "https://example.com/wrong"])).toThrow();
});

test("New project checks a single video as it checks a compilation's (no two-case rule)", async () => {
  const { checkVideos } = await import("../../src/writer/imports.ts");
  const drive = await import("../../src/writer/drive.ts");
  const before = drive.hooks.accessToken;
  drive.hooks.accessToken = () => Promise.reject(new Error("no Drive here"));
  try {
    const checks = await checkVideos({} as never, ["https://drive.google.com/drive/folders/1AbCdEfGhIjKlMnOpQrStUvWxYz"]);
    expect(checks).toHaveLength(1);
    expect(checks[0]!.reuse).toBe(false);
    expect(checks[0]!.problem).toContain("no Drive here");
  } finally {
    drive.hooks.accessToken = before;
  }
  expect(() => compilationLines(["https://www.youtube.com/watch?v=OVITtAlFG6M"])).toThrow("at least two cases");
});

test("a plain-http YouTube link is taken as https, not refused", () => {
  const [urls] = compilationLines(["http://youtube.com/watch?v=AR3tXqqmlus", "http://youtu.be/0v6XGfUgN1U"]);
  expect(urls).toEqual(["https://youtube.com/watch?v=AR3tXqqmlus", "https://youtu.be/0v6XGfUgN1U"]);
  expect(() => compilationLines(["http://youtube.com.evil.example/watch?v=AR3tXqqmlus", "https://youtu.be/0v6XGfUgN1U"])).toThrow("Unsupported");
});

test("a card that names one video twice lists it once; the same video from another start stays", () => {
  const twice = cardLinks("Case 1: https://www.youtube.com/watch?v=aaaaaaaaaaa\nCase 2: https://youtu.be/aaaaaaaaaaa\nCase 3: https://youtu.be/bbbbbbbbbbb", []);
  expect(twice.map(line)).toEqual(["https://www.youtube.com/watch?v=aaaaaaaaaaa", "https://youtu.be/bbbbbbbbbbb"]);
  const later = cardLinks("Case 1: https://youtu.be/aaaaaaaaaaa\nCase 2: https://youtu.be/aaaaaaaaaaa?t=600", []);
  expect(later.length).toBe(2);
});

test("a start written t=63, t=63s or t=1m3s is one start", () => {
  const card = cardLinks("Case 1: https://www.youtube.com/watch?v=aaaaaaaaaaa&t=63\nCase 2: https://www.youtube.com/watch?v=aaaaaaaaaaa&t=63s\nCase 3: https://youtu.be/aaaaaaaaaaa?t=1m3s\nCase 4: https://youtu.be/bbbbbbbbbbb&t=83s", []);
  expect(card.map(line)).toEqual(["https://www.youtube.com/watch?v=aaaaaaaaaaa&t=63", "https://youtu.be/bbbbbbbbbbb&t=83s"]);
});

afterEach(() => {
  useChannelsForTests([]);
  useMemoryHome(null);
});

test("a card says its channel: the one whose board it's on, or else the one a label names (#104)", () => {
  const board = (key: string, title: string, boardId: string | null) => ({ key, title, trello: boardId === null ? null : { boardId, name: title, url: "", lanes: [] } }) as unknown as Channel;
  useChannelsForTests([board("di", "Daily Interrogation", "6abfd240d4c0d819f0645800"), board("bc", "Bodycam Daily", null), board("old", "Old One", "dead00000000000000000000")]);
  const card = { name: "Predator Teacher", desc: "Case 1: https://youtu.be/aaaaaaaaaaa\nCase 2: https://youtu.be/bbbbbbbbbbb", board: "6abfd240d4c0d819f0645800", labels: [] };
  expect(pastedCard(card, "e2ILZPKP", "https://trello.com/c/e2ILZPKP", []).channel).toBe("di");
  expect(parse(card, true, [])!.channel).toBe("di");
  // A shared board (Raw Channels): the label that names a channel.
  expect(channelOfCard("69eb0000000000000000000a", ["urgent", "bodycam daily"])).toBe("bc");
  // Nothing to go on, or a relay that doesn't send the board yet: none.
  expect(channelOfCard(undefined, ["urgent"])).toBeNull();
  expect(pastedCard({ ...card, board: undefined }, "e2ILZPKP", "https://trello.com/c/e2ILZPKP", []).channel).toBeNull();
  // Two channels on one shared board: a label that names one of them disambiguates; no signal, none rather than a guess.
  useChannelsForTests([board("a", "A", "6abfd240d4c0d819f0645800"), board("b", "B", "6abfd240d4c0d819f0645800")]);
  expect(channelOfCard("6abfd240d4c0d819f0645800", ["A"])).toBe("a");
  expect(channelOfCard("6abfd240d4c0d819f0645800", [])).toBeNull();
});

test("a shared board's list resolves its channel exactly or fuzzily, and a pick is remembered", () => {
  const lane = (key: string, title: string, boardId: string, list = "") => ({ key, title, trello: { boardId, name: "Raw Channels", url: "", lanes: list === "" ? [] : [{ id: list, name: `${title} · Script` }] } }) as unknown as Channel;
  const boardId = "6abfd240d4c0d819f0645800";
  const listId = "6abfd240d4c0d819f0645801";
  useChannelsForTests([lane("di", "Daily Interrogation", boardId, listId), lane("bc", "Bodycam Daily", boardId)]);
  expect(channelOfCard(boardId, [], { list: listId })).toBe("di");
  expect(channelOfCard(boardId, [], { listName: "bodycam daily - script" })).toBe("bc");
  const data = fs.mkdtempSync(join(os.tmpdir(), "edit-trello-memory-"));
  useMemoryHome(data);
  const mystery = "6abfd240d4c0d819f0645802";
  expect(channelOfCard(boardId, [], { list: mystery })).toBeNull();
  rememberTrelloChannel({ board: boardId, list: mystery, listName: "Daily Interrogation" }, "di");
  expect(channelOfCard(boardId, [], { list: mystery })).toBe("di");
});
