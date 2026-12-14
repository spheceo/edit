// writer/style_learn.ts: a channel's script style learned from what a message
// brings (Sphe, Nov 24): which messages may ask for it, the references read
// from it, and a video rebuilt as the script it was made from (narration and
// clips in turn, the channel's furniture left out, measured), kept so it's
// never heard twice. YouTube, Scribe and Claude stand in.

import { afterEach, expect, test } from "bun:test";
import * as fs from "node:fs";

import type * as transcribe from "../../src/transcribe.ts";
import * as learn from "../../src/script/style_learn.ts";
import { fixtureHome } from "../helpers/home.ts";

const real = { ...learn.hooks };
afterEach(() => {
  Object.assign(learn.hooks, real);
});

test("a message may ask to learn a style when it asks for a way of writing and brings something to learn it from", () => {
  expect(learn.mayAsk("Learn the writing style from this https://youtu.be/5kFYKil24A0?si=GHgV9")).toBe(true);
  expect(learn.mayAsk("write it like Dr Insanity does https://www.youtube.com/@DrInsanity")).toBe(true);
  expect(learn.mayAsk(`Here's a Dr Insanity script, pick up the style:\n${"The detective leans in. ".repeat(80)}`)).toBe(true);
  // Footage, research or a style asked for with nothing to learn it from: not here.
  expect(learn.mayAsk("add this bodycam https://youtu.be/5kFYKil24A0")).toBe(false);
  expect(learn.mayAsk("write this one in the Dr Insanity style")).toBe(false);
  expect(learn.mayAsk("tighten the intro")).toBe(false);
});

test("a message's references: each video once, a channel, a Doc, and a long paste as a script, in order", () => {
  const pasted = "The detective leans in. ".repeat(80).trim();
  const { references, words } = learn.referencesIn(
    `Learn this style from https://youtu.be/5kFYKil24A0?si=x and https://www.youtube.com/watch?v=5kFYKil24A0, https://www.youtube.com/@DrInsanity and https://docs.google.com/document/d/abc123/edit.\n${pasted}`,
  );
  // The paste first, so links can never crowd it out.
  expect(references).toEqual([
    { kind: "text", text: expect.stringContaining("The detective leans in.") },
    { kind: "video", id: "5kFYKil24A0" },
    { kind: "channel", url: "https://www.youtube.com/@DrInsanity" },
    { kind: "page", url: "https://docs.google.com/document/d/abc123/edit" },
  ]);
  // The learner reads what was asked, and that a script was pasted, not the paste twice.
  expect(words).toContain("Learn this style from");
  expect(words).toContain("pasted a script");
  expect(words).not.toContain(pasted);
  // The ask after the paste, and a paste of one long paragraph.
  const lines = Array.from({ length: 30 }, (_, at) => `Line ${at}: the detective leans in and waits for him to talk.`).join("\n");
  expect(learn.split(`${lines}\nThat's a Dr Insanity script: write ours in this style.`)).toEqual(["That's a Dr Insanity script: write ours in this style.", lines]);
  expect(learn.mayAsk(`${lines}\nThat's a Dr Insanity script: write ours in this style.`)).toBe(true);
  expect(learn.mayAsk(`${lines}\nTighten the intro.`)).toBe(false);
  expect(learn.split(`Pick up the style: ${pasted}`)[1]).toContain("Pick up the style");
  // One long paragraph keeps its link as a reference and its words for the learner.
  const oneParagraph = learn.referencesIn(`Pick up the style of ${pasted} and also this one https://youtu.be/5kFYKil24A0`);
  expect(oneParagraph.references.map((one) => one.kind)).toEqual(["text", "video"]);
  expect(oneParagraph.words).toContain("Pick up the style of");
  // An ask that comes after the start of one long paragraph is still read.
  const late = `${pasted} So that's the narration: learn the writing style from it for this channel.`;
  expect(learn.split(late)[0]).toContain("learn the writing style from it");
  expect(learn.mayAsk(late)).toBe(true);
  // Past 6,000 characters, within any message's most: all of it is read.
  const later = `${"The detective leans in. ".repeat(270)}So learn the writing style from that.`;
  expect(later.indexOf("learn the writing style")).toBeGreaterThan(6_000);
  expect(learn.split(later)[0]).toBe(later);
  // With a link in it, near the most: still all of it, the link a reference.
  const linkedMiddle = `${"The detective leans in. ".repeat(160)}Learn the writing style from https://youtu.be/5kFYKil24A0 for this channel. ${"He waits. ".repeat(390)}`.trim();
  expect([...linkedMiddle].length).toBeGreaterThan(7_700);
  expect([...linkedMiddle].length).toBeLessThanOrEqual(learn.MOST_ASKED);
  expect(learn.split(linkedMiddle)[0]).toBe(linkedMiddle);
  expect(learn.referencesIn(linkedMiddle).references.some((one) => one.kind === "video")).toBe(true);
  // Past that, its start and its end are, where an ask is said.
  const longest = `${"The detective leans in. ".repeat(1_000)}So learn the writing style from that.`;
  expect(learn.split(longest)[0]).toContain("learn the writing style from that");
  expect([...learn.split(longest)[0]].length).toBeLessThanOrEqual(learn.MOST_ASKED);
  // A pasted script's own citations stay in it, never references of their own.
  const cited = Array.from({ length: 30 }, (_, at) => `Line ${at}: the detective leans in (https://news.example/${at}).`).join("\n");
  const withCites = learn.referencesIn(`Learn the style from this script:\n\n${cited}`);
  expect(withCites.references).toHaveLength(1);
  expect(withCites.references[0]!.kind).toBe("text");
  expect((withCites.references[0] as { text: string }).text).toContain("https://news.example/3");
  // A short script marked as following the ask is taken as one.
  const short = Array.from({ length: 10 }, (_, at) => `Line ${at}: the detective leans in and waits.`).join("\n");
  expect(learn.split(`Learn the writing style from the script below:\n${short}`)).toEqual(["Learn the writing style from the script below:", short]);
  expect(learn.mayAsk(`Learn the writing style from the script below:\n${short}`)).toBe(true);
  expect(learn.split(`Tighten the intro:\n${short}`)[1]).toBe("");
});

const word = (text: string, start: number, speaker: string): transcribe.Word => ({ text, start, end: start + 0.3, speaker });
const said = (text: string, start: number, speaker: string): transcribe.Word[] => text.split(" ").map((one, at) => word(one, start + at * 0.4, speaker));

test("a reference is held to its most as the routes count it, by code point", () => {
  const emoji = "🔪".repeat(60_000);
  expect(emoji.length).toBe(120_000);
  expect(learn.upTo(emoji, learn.MOST_PASTED)).toEqual([emoji, false]);
  const [kept, cut] = learn.upTo("🔪".repeat(learn.MOST_PASTED + 1), learn.MOST_PASTED);
  expect([[...kept].length, cut]).toEqual([learn.MOST_PASTED, true]);
});

test("a video's words are lines at each change of voice, pause or 45 words", () => {
  const lines = learn.linesOf([...said("He thought he was smart.", 0, "a"), ...said("Where were you?", 3, "b"), ...said("At home.", 5, "c"), ...said("Notice the pause.", 9, "a")]);
  expect(lines.map((one) => [one.n, one.voice, one.text])).toEqual([
    [1, "a", "He thought he was smart."],
    [2, "b", "Where were you?"],
    [3, "c", "At home."],
    [4, "a", "Notice the pause."],
  ]);
  expect(learn.linesOf(said(Array.from({ length: 50 }, (_, at) => `w${at}`).join(" "), 0, "a"))).toHaveLength(2);
});

const DETAILS: learn.Details = { title: "The Liar's Tell", channel: "Dr Insanity", seconds: 600, chapters: [{ at: 0, title: "Intro" }], description: "" };

test("a video is rebuilt as narration and clips in turn, its furniture left out and its pacing measured", () => {
  const lines = learn.linesOf([
    ...said("This is the moment he knew he was caught.", 0, "n"),
    ...said("Where were you that night?", 5, "d"),
    ...said("I was at home the whole time I swear.", 8, "s"),
    ...said("Notice how fast he answers.", 20, "n"),
    ...said("This video is sponsored by a VPN.", 40, "n"),
    ...said("Who else was there?", 60, "d"),
  ]);
  const marked = learn.markedOf(
    { narrator: "Dr Insanity, a calm analyst", voices: [{ voice: "d", who: "Detective" }, { voice: "s", who: "Suspect" }], narration: [{ from: 1, to: 1 }, { from: 4, to: 5 }], furniture: [{ from: 5, to: 5, what: "sponsor read" }] },
    lines.length,
  );
  const text = learn.rebuild(DETAILS, "https://youtu.be/x", lines, marked, true);
  expect(text).toContain('Dr Insanity, "The Liar\'s Tell" (10:00)');
  expect(text).toContain("[0:00] NARRATION\nThis is the moment he knew he was caught.");
  expect(text).toContain("CLIP");
  expect(text).toContain("Detective, Suspect");
  expect(text).toContain("Notice how fast he answers.");
  expect(text).not.toContain("sponsored");
  expect(text).toContain("Left out, the channel's own: sponsor read at 0:40.");
  expect(text).toContain("opens on narration, first clip at 0:05");
  expect(text).toContain("Chapters: 0:00 Intro");
  // A long stretch with no words is said as one, and counted as neither narration nor a clip.
  const gapped = learn.linesOf([...said("He thought he was smart.", 0, "n"), ...said("And then it all went wrong.", 24, "n"), ...said("Where were you?", 30, "d")]);
  const quiet = learn.rebuild(DETAILS, "https://youtu.be/x", gapped, learn.markedOf({ narrator: "x", voices: [], narration: [{ from: 1, to: 2 }], furniture: [] }, gapped.length), true);
  expect(quiet).toContain("NO WORDS 22 s");
  expect(quiet).toMatch(/narration \d+% of the story's time \(0:0[45] of/u);
  expect(quiet).toContain("with no words in 1 stretches");
  // From captions, it says so.
  expect(learn.rebuild(DETAILS, "https://youtu.be/x", lines, marked, false)).toContain("From YouTube's captions");
});

test("marks out of range are dropped, and a video with no narration isn't one to learn from", () => {
  expect(learn.markedOf({ narrator: "x", voices: [], narration: [{ from: 3, to: 99 }, { from: 9, to: 2 }], furniture: [] }, 5).narration).toEqual([{ from: 3, to: 5 }]);
  expect(() => learn.markedOf({ narrator: "x", voices: [], narration: [], furniture: [] }, 5)).toThrow("no narration");
});

test("a video is heard and marked once: the next style from it reads it back", async () => {
  const { app, cleanup } = fixtureHome("style-reference");
  try {
    let heard = 0;
    let marks = 0;
    learn.hooks.details = async () => DETAILS;
    learn.hooks.words = async () => {
      heard++;
      return [[...said("This is the moment he knew he was caught and he could not hide it anymore.", 0, "n"), ...Array.from({ length: 12 }, (_, at) => said(`Line ${at} of the interview right here.`, 10 + at * 4, at % 2 === 0 ? "d" : "s")).flat()], true];
    };
    learn.hooks.mark = async (_system, prompt) => {
      marks++;
      expect(prompt).toContain("L1 [0:00] voice n: This is the moment");
      return [{ narrator: "the host", voices: [{ voice: "d", who: "Detective" }, { voice: "s", who: "Suspect" }], narration: [{ from: 1, to: 1 }], furniture: [] }, 0.12];
    };
    const stages: string[] = [];
    const [read, cost] = await learn.readVideo(app.store.home, "5kFYKil24A0", new AbortController().signal, (text) => stages.push(text));
    expect(read.about).toBe('Dr Insanity, "The Liar\'s Tell" (10:00) https://youtu.be/5kFYKil24A0');
    expect(read.text).toContain("NARRATION");
    expect(cost).toBe(0.12);
    expect(stages.some((one) => one.includes("Telling the narrator"))).toBe(true);
    const [again, more] = await learn.readVideo(app.store.home, "5kFYKil24A0", new AbortController().signal, () => {});
    expect(again).toEqual(read);
    expect(more).toBe(0);
    expect([heard, marks]).toEqual([1, 1]);
    expect(fs.existsSync(`${app.store.home}/cache/style-references/5kFYKil24A0/reference.json`)).toBe(true);
  } finally {
    cleanup();
  }
});

test("a message that only mentions a style goes on as it would have, before anything is read or a teacher is needed", async () => {
  const { home, cleanup } = fixtureHome("style-intent");
  try {
    let read = 0;
    let asked = "";
    learn.hooks.details = async () => {
      read++;
      return DETAILS;
    };
    learn.hooks.intent = async (words) => {
      asked = words;
      return [false, 0.01];
    };
    const script = { id: "s1", title: "Case", channel: "ch-test" } as never;
    const job = { id: "j", signal: new AbortController().signal, stage: () => {} };
    const outcome = await learn.learnNow(home, `${home}/s1`, script, { request: "Cite this article and keep the existing style https://example.com/news", focus: { selected: [], picked: null, playheadMs: null } }, job);
    expect(outcome).toBe("not a style");
    expect(asked).toContain("keep the existing style");
    expect(read).toBe(0);
  } finally {
    cleanup();
  }
});
