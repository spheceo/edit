// A project's Trello card follows its video to the board's review and done lists, when the board has them (#187).

import { expect, test } from "bun:test";

import { moveCard, pickList } from "../src/trello_stages.ts";
import { NoSuchList } from "../src/writer/trello.ts";

const board = (lists: string[]) => {
  const asked: string[] = [];
  const move = async (_card: string, list: string) => {
    asked.push(list);
    const found = lists.find((one) => one.toLowerCase() === list.toLowerCase());
    if (found === undefined) throw new NoSuchList(`The board has no list called ${list}.`, lists);
    return { id: "c", name: "Card", url: "https://trello.com/c/x", boardName: "Board", listName: found };
  };
  return { asked, move };
};

test("the first stage list the board really has is chosen, case aside", () => {
  expect(pickList(["Script in progress", "EDITED", "Done"], ["In review", "Edited"])).toBe("EDITED");
  expect(pickList(["Ideas"], ["Done", "Published"])).toBeNull();
});

test("a share moves the card to the board's review list in at most two asks; a board without one is left alone", async () => {
  const withReview = board(["Script in progress", "Ready for review", "Done"]);
  expect(await moveCard("https://trello.com/c/x", "shared", withReview.move)).toEqual({ listName: "Ready for review" });
  expect(withReview.asked).toEqual(["In review", "Ready for review"]);
  const without = board(["Ideas", "Script in progress"]);
  expect(await moveCard("https://trello.com/c/x", "shared", without.move)).toBeNull();
  expect(without.asked).toEqual(["In review"]);
  const done = board(["Done"]);
  expect(await moveCard("https://trello.com/c/x", "done", done.move)).toEqual({ listName: "Done" });
  // Trello itself failing is said, not thrown.
  expect(await moveCard("https://trello.com/c/x", "done", async () => Promise.reject(new Error("Trello did not answer.")))).toEqual({ problem: "Trello did not answer." });
});
