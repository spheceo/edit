import { describe, expect, it } from "vitest";
import { shapeOf, unlinkedCases } from "./several";

const both = { single: true, compilation: true };

describe("what several videos in New project make", () => {
  it("Courtroom videos are one case until the person says otherwise (Marc, Nov 9: several POVs aren't a compilation)", () => {
    expect(shapeOf({ kind: "courtroom", reused: false, title: "Judge Loses It at Defendant", picked: null, may: both })).toEqual({ shape: "case", fixed: null });
  });

  it("a title that starts with \"When\" is Repack's standard compilation", () => {
    expect(shapeOf({ kind: "courtroom", reused: false, title: "When Judges Lose Their Patience", picked: null, may: both }).shape).toBe("compilation");
    expect(shapeOf({ kind: "courtroom", reused: false, title: "“When” the Gavel Falls", picked: null, may: both }).shape).toBe("compilation");
  });

  it("the person's pick wins over the title", () => {
    expect(shapeOf({ kind: "courtroom", reused: false, title: "When Judges Lose Their Patience", picked: "case", may: both })).toEqual({ shape: "case", fixed: null });
    expect(shapeOf({ kind: "courtroom", reused: false, title: "Judge Loses It", picked: "compilation", may: both })).toEqual({ shape: "compilation", fixed: null });
  });

  it("a reused case makes it a compilation, whatever was picked", () => {
    const got = shapeOf({ kind: "courtroom", reused: true, title: "Judge Loses It", picked: "case", may: both });
    expect(got.shape).toBe("compilation");
    expect(got.fixed).toMatch(/already covered/);
  });

  it("only Courtroom joins videos into one case: bodycam and interrogation videos are a compilation", () => {
    for (const kind of ["foia", "interrogation"] as const) {
      const got = shapeOf({ kind, reused: false, title: "Officer Arrests Man", picked: "case", may: both });
      expect(got.shape).toBe("compilation");
      expect(got.fixed).toMatch(/Drive folder/);
    }
  });

  it("someone who may write only cases, or only compilations, gets that one", () => {
    expect(shapeOf({ kind: "courtroom", reused: false, title: "When Judges Snap", picked: "compilation", may: { single: true, compilation: false } })).toEqual({ shape: "case", fixed: "Your account writes Courtroom cases, not compilations." });
    expect(shapeOf({ kind: "courtroom", reused: false, title: "Judge Snaps", picked: "case", may: { single: false, compilation: true } })).toEqual({ shape: "compilation", fixed: "Your account writes Courtroom compilations, not single cases." });
  });

  it("a channel's videos are one case or a compilation as the channel makes them, whatever its kind or title (Edit V2)", () => {
    const may = { single: true, compilation: true };
    expect(shapeOf({ kind: undefined, reused: false, title: "When cops", picked: null, may, channel: { compilation: false } }).shape).toBe("case");
    expect(shapeOf({ kind: undefined, reused: false, title: "A case", picked: "case", may, channel: { compilation: true } }).shape).toBe("compilation");
    expect(shapeOf({ kind: undefined, reused: true, title: "A case", picked: null, may, channel: { compilation: false } }).shape).toBe("compilation");
  });
});

describe("the cases a paste names without a link", () => {
  const A = "https://youtu.be/aaaaaaaaaaa";
  const B = "https://youtu.be/bbbbbbbbbbb";
  it("a case's link is on its line or below it, up to the next case", () => {
    expect(unlinkedCases(["Case 1: The arrest", A, "Case 2: The park", "Notes on it", B])).toEqual([]);
    expect(unlinkedCases([`Case 1: The arrest ${A}`, "Case 2: The park", `Case 3: The diner ${B}`])).toEqual(["Case 2: The park"]);
    expect(unlinkedCases(["Case 1: The arrest", A, "Case 2: The park"])).toEqual(["Case 2: The park"]);
    expect(unlinkedCases(["Case 1: The arrest", `Case 2: The park ${A}`])).toEqual(["Case 1: The arrest"]);
    expect(unlinkedCases(["Case 1: The arrest", A, "Case 2: The park", "Reuse this one"])).toEqual([]);
  });
  it("a case listed first and linked further down is linked", () => {
    expect(unlinkedCases(["Case 1", "Case 2", "Case 1: The arrest", A, "Case 2: The park", B])).toEqual([]);
  });
  it("links outside the cases are any of theirs: only as many as they fall short are missing", () => {
    const listed = ["Case 1: The arrest", "Case 2: The park", "Case 3: The diner"];
    const which = "of Case 1: The arrest, Case 2: The park and Case 3: The diner";
    expect(unlinkedCases([...listed, A, B])).toEqual([`One ${which}`]);
    expect(unlinkedCases([...listed, A])).toEqual([`One ${which}`, `Another ${which}`]);
    expect(unlinkedCases([A, ...listed])).toEqual([`One ${which}`, `Another ${which}`]);
    // "Reuse" in a note, or beside links, is no link of its own.
    expect(unlinkedCases([...listed, "Notes: we reuse the B-roll", A, B])).toEqual([`One ${which}`]);
    expect(unlinkedCases(["We reuse the B-roll", ...listed, A, B])).toEqual([`One ${which}`]);
    expect(unlinkedCases([...listed, A, `REUSE ${B} https://trello.com/c/AbCdEf12`])).toEqual([`One ${which}`]);
    expect(unlinkedCases([...listed, `${A} ${B}`, "https://youtu.be/ccccccccccc"])).toEqual([]);
    expect(unlinkedCases(["Case 1: The arrest", "Case 2: The park", A, B])).toEqual([]);
    expect(unlinkedCases([A, B, "Case 1: The arrest"])).toEqual([]);
    expect(unlinkedCases([A, B])).toEqual([]);
  });
  it("cases with no links at all are all missing theirs", () => {
    expect(unlinkedCases(["Case 4: The diner"])).toEqual(["Case 4: The diner"]);
  });
});
