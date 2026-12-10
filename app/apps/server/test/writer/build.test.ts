import { expect, test } from "bun:test";

import type { Script, Word } from "@edit/types/writer";

import { call, finishPhase, finishSystemFor, keepAnyway, newDraft, sectionPhase, stepsSystem, stoppedShort, toolsOf, type Draft } from "../../src/writer/build.ts";
import { formatOf } from "../../src/writer/formats.ts";

function script(): Script {
  const words: Word[] = Array.from({ length: 40 }, (_, index) => ({ id: `w${index}`, text: index % 5 === 4 ? "end." : `word${index}`, startMs: index * 1000, endMs: index * 1000 + 800 }));
  return { id: "s1", title: "A case", sourceKind: "youtube", sourceUrl: "", originalPath: "", status: "ready", stage: "", progress: 100, error: null, durationMs: 40_000, words, clips: [], overview: [], revision: 1, createdAt: 0, updatedAt: 0, proxyPath: null };
}

const steps = (): Draft => newDraft("steps", script(), []);

test("checks each item as it arrives and adds nothing on a refusal", () => {
  const draft = steps();
  let [said, refused] = call(draft, "add_section", { items: [{ kind: "clip", firstWordId: "w0", lastWordId: "w4" }, { kind: "cut-in", narration: "An intro — with a dash." }] });
  expect(refused).toBe(true);
  expect(said).toContain("Item 2");
  expect(said).toContain("em dash");
  expect(call(draft, "read_plan", {})[0]).toBe("The plan is empty.");
  [said, refused] = call(draft, "add_section", { items: [{ kind: "clip", firstWordId: "w0", lastWordId: "w4" }, { kind: "cut-in", narration: "An intro." }] });
  expect(refused).toBe(false);
  expect(said).toContain("i1 clip w0–w4");
  expect(said).toContain("i2 cut-in");
  [said, refused] = call(draft, "add_section", { items: [{ kind: "clip", firstWordId: "w9", lastWordId: "w3" }] });
  expect(refused).toBe(true);
  expect(said).toContain("Invalid clip range");
});

test("repairs by id and finishes once the whole plan passes", () => {
  const draft = steps();
  call(draft, "add_section", { items: [{ kind: "clip", firstWordId: "w0", lastWordId: "w4" }, { kind: "cut-in", narration: "An intro." }] });
  // No outro yet: the whole-plan check says so, and nothing is saved.
  let [said, refused] = call(draft, "finish", { report: "Done." });
  expect(refused).toBe(true);
  expect(said).toContain("outro");
  call(draft, "add_section", { items: [{ kind: "clip", firstWordId: "w5", lastWordId: "w9" }, { kind: "cut-in", narration: "A middle." }, { kind: "clip", firstWordId: "w0", lastWordId: "w9" }, { kind: "cut-in", narration: "The outro." }] });
  [said, refused] = call(draft, "replace_items", { from: "i4", to: "i4", items: [{ kind: "cut-in", narration: "A better middle." }] });
  expect(refused).toBe(false);
  expect(said).toContain("Replaced 1");
  [said, refused] = call(draft, "review_plan", {});
  expect(refused).toBe(false);
  expect(said.startsWith("It passes")).toBe(true);
  [said, refused] = call(draft, "finish", { report: "A short case." });
  expect(refused).toBe(false);
  expect(said.startsWith("Saved")).toBe(true);
  expect(draft.done).not.toBeNull();
});

test("a refused replacement changes nothing", () => {
  const draft = steps();
  call(draft, "add_section", { items: [{ kind: "clip", firstWordId: "w0", lastWordId: "w4" }, { kind: "cut-in", narration: "An intro." }] });
  expect(call(draft, "replace_items", { from: "i1", to: "i2", items: [{ kind: "cut-in", narration: "" }] })[1]).toBe(true);
  const [said] = call(draft, "read_plan", {});
  expect(said).toContain("i1 clip");
  expect(said).toContain("i2 cut-in");
});

test("a fast build's phases each take only their own tools", () => {
  const outline = newDraft("outline", script(), []);
  let [said, refused] = call(outline, "add_section", { items: [{ kind: "clip", firstWordId: "w0", lastWordId: "w4" }] });
  expect(refused).toBe(true);
  expect(said).toContain("set_outline");
  [said, refused] = call(outline, "set_outline", { sections: [{ title: "Opening", plan: "w0 to w4, then the intro.", footageSeconds: 5 }, { title: "Ending", plan: "w5 to w9, then the outro.", footageSeconds: 5 }], report: "Short." });
  expect(refused).toBe(false);
  expect(said).toContain("2 sections");
  expect(outline.outline?.sections).toHaveLength(2);
  const section = newDraft("section", script(), []);
  [said, refused] = call(section, "finish_section", {});
  expect(refused).toBe(true);
  expect(said).toContain("no items");
  expect(call(section, "finish", { report: "Done." })[1]).toBe(true);
  call(section, "add_section", { items: [{ kind: "clip", firstWordId: "w0", lastWordId: "w4" }, { kind: "cut-in", narration: "An intro." }] });
  [said, refused] = call(section, "finish_section", { note: "Ends on the arrest." });
  expect(refused).toBe(false);
  expect(said.startsWith("Section saved")).toBe(true);
  // Only a fast build lists the fast tools, and every phase the same ones.
  const names = (draft: Draft) => toolsOf(draft).map((tool) => (tool as { name: string }).name);
  expect(names(outline)).toContain("set_outline");
  expect(names(outline)).toEqual(names(section));
  expect(names(steps())).not.toContain("set_outline");
});

test("a section after the first writes as if a cut-in came before", () => {
  const outline = { sections: [{ title: "Opening", plan: "The intro.", seconds: 60 }, { title: "Ending", plan: "The outro.", seconds: 60 }], opening: null, report: "Short." };
  expect(sectionPhase(outline, 0)).toContain("opens the script");
  expect(sectionPhase(outline, 1)).toContain("ends the script");
  expect(sectionPhase(outline, 1)).toContain("a cut-in has already come before it");
  expect(finishPhase(outline, ["", ""], [1])).toContain("Section 2 came back empty");
});

test("the prompt asks for tools, not one answer", () => {
  const given = script();
  const prompt = stepsSystem(given, formatOf("interrogation", false, given.title));
  expect(prompt).not.toContain("answer ONCE");
  expect(prompt).toContain("WRITING THE PLAN WITH WRITER'S TOOLS");
  expect(prompt).not.toContain("your answer is the build_script plan");
});

test("a whole plan Claude stopped without finishing is kept as finish would keep it; one that doesn't compile isn't", () => {
  // JJ's Mac, Nov 4-11: 9 of 39 builds' finish turns ended without calling finish, each build thrown away.
  const whole = steps();
  call(whole, "add_section", { items: [{ kind: "clip", firstWordId: "w0", lastWordId: "w4" }, { kind: "cut-in", narration: "An intro." }, { kind: "clip", firstWordId: "w5", lastWordId: "w9" }, { kind: "cut-in", narration: "A middle." }, { kind: "clip", firstWordId: "w0", lastWordId: "w9" }, { kind: "cut-in", narration: "The outro." }] });
  expect(call(whole, "review_plan", {})[0]).toStartWith("It passes");
  expect(stoppedShort(whole, null)).toBe(true);
  expect(stoppedShort(whole, new Error("overloaded"))).toBe(false);
  expect(stoppedShort(whole, null, AbortSignal.abort())).toBe(false);
  expect(keepAnyway(whole, "A short case.")).toBe(true);
  expect(whole.done ?? whole.best).not.toBeNull();
  expect((whole.done ?? whole.best)![1]).toBe("A short case.");
  expect(stoppedShort(whole, null)).toBe(false);
  // No outro: it doesn't compile, so nothing is saved and the build fails as before.
  const partial = steps();
  call(partial, "add_section", { items: [{ kind: "clip", firstWordId: "w0", lastWordId: "w4" }, { kind: "cut-in", narration: "An intro." }] });
  expect(keepAnyway(partial, "Done.")).toBe(false);
  expect(partial.done).toBeNull();
  expect(partial.best).toBeNull();
});

test("the log keeps each tool call, a refused one with what it was told", () => {
  const draft = steps();
  call(draft, "read_plan", {});
  call(draft, "finish", { report: "Done." });
  expect(draft.trail[0]).toBe("read_plan");
  expect(draft.trail[1]).toStartWith("finish (refused: ");
});

test("a FOIA case opening no source dates is refused, then kept without its date on a second finish, the producer told", () => {
  // JJ's "6-Year-Old Secretly Calls 911…" (Nov 14-16): no article matched the case and the footage says no date, so every
  // finish was refused for the date, Claude rightly wouldn't guess one, and each build ended "Claude stopped".
  const foia = (opening: string): Draft => {
    const draft = newDraft("steps", { ...script(), kind: "foia" }, []);
    call(draft, "set_opening", { opening: "two-split" });
    call(draft, "add_section", { items: [{ kind: "clip", firstWordId: "w0", lastWordId: "w4" }, { kind: "cut-in", narration: "Officers have just arrived at what looks like a routine call…" }, { kind: "clip", firstWordId: "w5", lastWordId: "w9" }, { kind: "cut-in", narration: opening }, { kind: "clip", firstWordId: "w0", lastWordId: "w19" }, { kind: "cut-in", narration: "In the end, she was charged." }] });
    return draft;
  };
  const undated = foia("A six-year-old in Fairborn, Ohio, called 911 about her mother…");
  // Looking (review_plan) doesn't count as a finish.
  expect(call(undated, "review_plan", {})[0]).toContain("verified date");
  expect(call(undated, "review_plan", {})[0]).toContain("verified date");
  let [said, refused] = call(undated, "finish", { report: "No source gives the date." });
  expect(refused).toBe(true);
  expect(said).toContain("never guess one: call finish again");
  [said, refused] = call(undated, "finish", { report: "No source gives the date." });
  // Kept undated (here then judged on its length, as any plan is: a 40 s test script is off target, and a second finish keeps that).
  if (refused) [said, refused] = call(undated, "finish", { report: "No source gives the date." });
  expect(refused).toBe(false);
  const kept = (undated.done ?? undated.best)!;
  expect(kept[1]).toContain("No source gives this case's date");
  // A dated one is never told so.
  const dated = foia("On March 3, 2023, a six-year-old in Fairborn, Ohio, called 911 about her mother…");
  expect(call(dated, "review_plan", {})[0]).not.toContain("verified date");
  call(dated, "finish", { report: "Dated." });
  call(dated, "finish", { report: "Dated." });
  expect((dated.done ?? dated.best)![1]).not.toContain("No source gives");
  // Left unfinished for want of the date alone, it's kept so rather than thrown away.
  const left = foia("A six-year-old in Fairborn, Ohio, called 911 about her mother…");
  call(left, "review_plan", {});
  expect(keepAnyway(left, "Left.")).toBe(true);
  expect((left.done ?? left.best)![1]).toContain("No source gives this case's date");
});

test("the finish pass reads the joined plan and the ask, never the transcript", () => {
  const given = script();
  const system = finishSystemFor(given, "Keep it tight.");
  expect(system).not.toContain("Full transcript");
  expect(system).not.toContain("word0");
  expect(system).toContain("read_plan");
  expect(system).toContain("Keep it tight.");
});

test("a finish writes a misheard person's name one way and says so in the report", () => {
  const draft = newDraft("steps", script(), [], ["Darrell Burton"]);
  call(draft, "add_section", { items: [
    { kind: "clip", firstWordId: "w0", lastWordId: "w4" },
    { kind: "cut-in", narration: "Darrel Burton was arrested." },
    { kind: "clip", firstWordId: "w5", lastWordId: "w9" },
    { kind: "cut-in", narration: "Darrel Burton said nothing." },
    { kind: "clip", firstWordId: "w0", lastWordId: "w9" },
    { kind: "cut-in", narration: "The outro." },
  ] });
  const [said, refused] = call(draft, "finish", { report: "A short case." });
  expect(refused).toBe(false);
  expect(said).toContain("Saved");
  expect(draft.done?.[1]).toContain("Name spellings unified: Darrel Burton → Darrell Burton");
  expect(draft.done?.[0].clips.filter((clip) => clip.kind === "cut-in").map((clip) => clip.narration)).toEqual(["Darrell Burton was arrested.", "Darrell Burton said nothing.", "The outro."]);
});
