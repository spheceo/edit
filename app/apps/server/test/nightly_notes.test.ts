// The nightly's summary groups issue commits instead of calling every one "other" (#177).

import { expect, test } from "bun:test";

import { groupOf, issueRefs, notes } from "../../../scripts/nightly-notes.ts";

test("nightly notes group commits by their issue, then leave truly ungrouped changes as others", () => {
  expect(groupOf("Clips and media are read from the shell (#179)")?.key).toBe("#179");
  expect(groupOf("A plan item (Dec 8 audit, item B)")?.key).toBe("Dec 8 audit, item B");
  const out = notes("nightly-1", ["Clips are read (#179)", "Media is read (#179)", "Effects are set (#183)", "A wording fix"].map((subject) => ({ subject })), "");
  expect(out.split("\n")[0]).toBe("**4 changes since nightly-1:** #179 ×2, #183 ×1, 1 other.");
  expect(out).not.toContain("4 others");
});

test("a commit naming several issues, however it writes them, is listed under each (#177)", () => {
  expect(issueRefs("Narration can be held (#133 #134)")).toEqual(["#133", "#134"]);
  expect(issueRefs("Waits say what they wait on (#144) (#175) (#184)")).toEqual(["#144", "#175", "#184"]);
  expect(issueRefs("Lessons wait out outages (#173, #174, #188)")).toEqual(["#173", "#174", "#188"]);
  expect(issueRefs("Exports refuse early without room")).toEqual([]);
  const out = notes("nightly-1", ["Narration can be held (#133 #134)", "Pauses persist (#134)"].map((subject) => ({ subject })), "");
  expect(out.split("\n")[0]).toBe("**2 changes since nightly-1:** #134 ×2, #133 ×1.");
  expect(out).toContain("### #133\n- Narration can be held");
});
