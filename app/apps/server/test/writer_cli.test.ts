// Writer CLI commands (#131, #135, #141, #187): their small pure pieces, the
// done state shown beside scripts/projects (#130), and which commands may
// start Edit. The server routes themselves are covered by writer/trello and
// later tests.

import { expect, test } from "bun:test";

import * as fs from "node:fs";
import * as os from "node:os";
import * as nodePath from "node:path";

import { listKey, trelloMove } from "../../relay/src/trello.ts";
import { HELP, projectsTable, startsServer } from "../src/cli.ts";
import { scriptForCard, sourceIsCard } from "../src/cli_card.ts";
import { needsFirstBuild, scriptsTable, versionsText } from "../src/cli_script.ts";
import type { TrelloCardForScript } from "../src/cli_writer_start.ts";
import type { WriterScriptRef } from "../src/cli_client.ts";
import * as autoEdit from "../src/writer_auto_edit.ts";
import * as writerStore from "../src/script/store.ts";

const script: WriterScriptRef = {
  id: "b6b323fd-81c0-4d6e-9c1f-123456789abc",
  short: "eejan",
  title: "Predator Teacher",
  channel: "ch-1",
  trello: "https://trello.com/c/AbCd1234/predator-teacher",
  status: "ready",
  stage: null,
  revision: 1,
  reviewUrl: null,
  reviewToken: null,
  reviewVersion: null,
  proposalsCount: 0,
  building: false,
  sharing: null,
  editProject: null,
  updatedAt: Date.now(),
};

test("a script that was never built is sent to script build, while a built one may be revised", () => {
  expect(needsFirstBuild({ builtAt: undefined, clips: [] })).toBe(true);
  expect(needsFirstBuild({ builtAt: undefined, clips: [{ id: "whole" }] })).toBe(true);
  // Several source clips of an unbuilt compilation are footage, not writing: still its first build.
  expect(needsFirstBuild({ builtAt: undefined, clips: [{ id: "a" }, { id: "b" }] })).toBe(true);
  expect(needsFirstBuild({ builtAt: undefined, clips: [{ id: "a" }, { id: "narration", kind: "cut-in" }] })).toBe(false);
  expect(needsFirstBuild({ builtAt: 123, clips: [] })).toBe(false);
});

test("edit card finds the script by its saved Trello link before falling back to its title", () => {
  const card = { id: "AbCd1234", url: "https://trello.com/c/AbCd1234/predator-teacher", name: "Predator Teacher", lines: [] } as TrelloCardForScript;
  expect(scriptForCard(card, [{ ...script, title: "Another title" }])?.id).toBe(script.id);
  expect(scriptForCard({ ...card, url: "https://trello.com/c/other999/other" }, [script])?.id).toBe(script.id);
  expect(scriptForCard({ ...card, url: "https://trello.com/c/other999/other", name: "No match" }, [script])).toBeNull();
});

test("done scripts and projects say done in their tables", () => {
  expect(scriptsTable([{ ...script, done: true }], 120)).toContain("done");
  const project = { id: "p1793450000000-abc", short: "k3x9a", name: "Predator Teacher", channel: null, cloud: true, here: true, locked_by: null, modified_ms: Date.now(), done: true };
  expect(projectsTable([project], new Map(), 120)).toContain("done");
});

test("Trello list names match exactly apart from case and spacing", () => {
  expect(listKey(" Done ")).toBe("done");
  expect(listKey("PUBLISHED")).toBe("published");
  expect(listKey("Done editing")).not.toBe("done");
});

test("a card source matches by its card id, however the link's slug is written", () => {
  const card = { id: "AbCd1234" };
  expect(sourceIsCard("https://trello.com/c/AbCd1234/999-any-title", card)).toBe(true);
  expect(sourceIsCard("https://trello.com/c/AbCd1234", card)).toBe(true);
  expect(sourceIsCard("https://trello.com/c/Other123/999-any-title", card)).toBe(false);
});

test("a script keeps its Trello card in its body and list summary, and an auto-edit queues on disk", () => {
  const home = fs.mkdtempSync(nodePath.join(os.tmpdir(), "edit-writer-cli-"));
  try {
    const data = writerStore.dataDir(home);
    const id = "11111111-1111-4111-8111-111111111111";
    const dir = writerStore.scriptDir(data, id);
    const body = { id, title: "Predator Teacher", sourceKind: "youtube", sourceUrl: "https://youtu.be/aaaaaaaaaaa", originalPath: "", status: "processing", stage: "importing", progress: 0, error: null, durationMs: 0, words: [], clips: [], overview: [], revision: 0, createdAt: 0, updatedAt: 0, proxyPath: null, trello: "https://trello.com/c/AbCd1234/predator-teacher" } as Parameters<typeof writerStore.write>[1];
    writerStore.write(dir, body);
    expect(writerStore.summary(writerStore.read(dir)).trello).toBe(body.trello);
    autoEdit.queue(home, id, { start: true, prompt: "Start the editing workflow.", card: body.trello, hold: true });
    expect(autoEdit.waiting(home, id)).toMatchObject({ start: true, prompt: "Start the editing workflow.", card: body.trello, hold: true });
  } finally {
    fs.rmSync(home, { recursive: true, force: true });
  }
});

test("the relay moves a card to the one board list of the name, and says when there is none", async () => {
  const before = globalThis.fetch;
  const calls: string[] = [];
  globalThis.fetch = (async (input: unknown) => {
    const url = String(input);
    calls.push(url);
    if (url.includes("/cards/AbCd1234?")) return new Response(JSON.stringify({ id: "card-long", name: "Predator Teacher", url: "https://trello.com/c/AbCd1234/predator", idBoard: "board1", board: { name: "Interrogation" } }));
    if (url.includes("/boards/board1/lists?")) return new Response(JSON.stringify([{ id: "list-open", name: "Script in progress" }, { id: "list-done", name: url.includes("done") ? "Done" : "Done" }]));
    return new Response(JSON.stringify({}), { status: 200 });
  }) as typeof fetch;
  try {
    const moved = await trelloMove("AbCd1234", "done", { TRELLO_API_KEY: "key", TRELLO_TOKEN: "token" });
    expect(moved.status).toBe(200);
    expect(await moved.json()).toMatchObject({ list: "list-done", listName: "Done", boardName: "Interrogation" });
    expect(calls.some((url) => url.includes("idList=list-done"))).toBe(true);
  } finally {
    globalThis.fetch = before;
  }

  globalThis.fetch = (async (input: unknown) => {
    const url = String(input);
    if (url.includes("/cards/AbCd1234?")) return new Response(JSON.stringify({ id: "card-long", name: "Predator Teacher", url: "https://trello.com/c/AbCd1234/predator", idBoard: "board1", board: { name: "Interrogation" } }));
    if (url.includes("/boards/board1/lists?")) return new Response(JSON.stringify([{ id: "list-open", name: "Script in progress" }]));
    return new Response(JSON.stringify({}), { status: 200 });
  }) as typeof fetch;
  try {
    const missing = await trelloMove("AbCd1234", "done", { TRELLO_API_KEY: "key", TRELLO_TOKEN: "token" });
    expect(missing.status).toBe(404);
    expect(await missing.json()).toMatchObject({ lists: ["Script in progress"] });
  } finally {
    globalThis.fetch = before;
  }
});

test("new Writer CLI commands are in help and classified for starting Edit", () => {
  for (const words of ["edit script new", "edit script build", "edit done <id|link>", "edit card <trello-card-url>"]) expect(HELP).toContain(words);
  expect(startsServer("script", ["new", "https://youtu.be/x"])).toBe(true);
  expect(startsServer("script", ["build", "abc"])).toBe(true);
  expect(startsServer("script", ["abc"])).toBe(false);
  expect(startsServer("done", ["abc"])).toBe(true);
  expect(startsServer("card", ["https://trello.com/c/abc123"])).toBe(false);
  expect(startsServer("card", ["https://trello.com/c/abc123", "--move", "done"])).toBe(true);
});

test("edit script versions lists newest first, says who made each, and how to bring one back (#189)", () => {
  const now = Date.now();
  const text = versionsText(
    [
      { id: "v1", at: now - 3_600_000, author: "claude", summary: "197 clips, 41 cut-ins" },
      { id: "v2", at: now - 60_000, author: "edit", summary: "95 clips removed · 41 cut-ins removed" },
    ],
    "7iwsd",
    200,
  );
  const lines = text.split("\n");
  expect(lines[1]).toContain("v2");
  expect(lines[1]).toContain("the edit");
  expect(lines[2]).toContain("Writer");
  expect(lines.at(-1)).toBe("Bring one back: edit script restore 7iwsd <version>");
  expect(HELP).toContain("edit script restore <id|link> <version>");
  expect(versionsText([], "x")).toBe("No saved versions yet");
});

test("edit scripts --all shows cloud scripts on other machines and help lists script pull (#196)", () => {
  const rendered = scriptsTable(
    [
      { ...script, here: true },
      { ...script, id: "22222222-2222-4222-8222-222222222222", short: "badm", title: "Bad Moms", here: false, holder: "MacBook-Air" },
    ],
    140,
  );
  expect(rendered).toContain("where");
  expect(rendered).toContain("here");
  expect(rendered).toContain("cloud (MacBook-Air)");
  expect(HELP).toContain("edit scripts [--all]");
  expect(HELP).toContain("edit script pull <id|title|link>");
});
