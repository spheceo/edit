// A nightly's notes (scripts/nightly-notes.ts) are public: they name nobody on the team.
import { describe, expect, it } from "vitest";

import { changesIn, notes, withoutNames } from "../../../../scripts/nightly-notes";

const team = ["Ann", "Bo", "", "Ann Lee"];

describe("a nightly's notes name nobody", () => {
  it("says a teammate for each name, however it's written", () => {
    expect(withoutNames("Ann's Mac installs it, as Bo asked", team)).toBe("A teammate's Mac installs it, as a teammate asked");
    expect(withoutNames("The voice is ann's (Ann Lee, Nov 3)", team)).toBe("The voice is a teammate's (a teammate, Nov 3)");
    expect(withoutNames("Ann and Bo can both edit", team)).toBe("Teammates can both edit");
    expect(withoutNames("Annotations and Bo-ring boards stay", team)).toBe("Annotations and Bo-ring boards stay");
  });

  it("catches someone new by their computer, and a private address, with no list", () => {
    expect(withoutNames("Exports finish on Newcomer's old MacBook", [])).toBe("Exports finish on a teammate's old MacBook");
    expect(withoutNames("CI's Mac runs it; nobody's Mac waits. Nobody's Mac waits", [])).toBe("CI's Mac runs it; nobody's Mac waits. Nobody's Mac waits");
    expect(withoutNames("Opens at box.tail12ab.ts.net:5173", [])).toBe("Opens at a private address");
  });

  it("holds for every line, the reason it was forced included", () => {
    const text = notes("nightly-1", [{ subject: "Ann's Mac plays again (#12)" }, { subject: "Bo can sign in: it hung" }], "Ann can't export", team);
    expect(text).not.toMatch(/\b(Ann|Bo)\b/);
    expect(text).toContain("- A teammate's Mac plays again");
    expect(text).toContain("- A teammate can sign in");
    expect(text).toContain("the nightly before: A teammate can't export*");
  });
});

it("a message with no blank line under its first line gives that line alone", () => {
  expect(changesIn("Work stays put\nTwo edits were paused.\n\nFixes #1\n\0An export waits (#2)\n\nIt gave up.\n\0")).toEqual([{ subject: "Work stays put" }, { subject: "An export waits (#2)" }]);
});
