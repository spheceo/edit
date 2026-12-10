// The narration hold's state file and the hard no-spend rule in voiceover.generate (#133).

import { expect, test } from "bun:test";

import * as narrationHold from "../src/narration_hold.ts";
import * as voiceover from "../src/voiceover.ts";
import { fixtureHome } from "./helpers/home.ts";

test("a held project drafts once, clears on approval, and voiceover.generate pays nothing while held", async () => {
  const home = fixtureHome("narration-hold");
  try {
    const project = home.store.create("Held", { width: 1920, height: 1080, fps: 30 }).project.id;
    expect(narrationHold.held(home.home, project)).toBe(false);
    narrationHold.hold(home.home, project);
    expect(narrationHold.held(home.home, project)).toBe(true);
    narrationHold.drafted(home.home, project, 1, ["Line one", "Line two"]);
    expect(narrationHold.get(home.home, project)).toMatchObject({ drafted_turn: 1, lines: ["Line one", "Line two"] });
    // Even with no script yet, this answers before any voice path can run: nothing is paid for.
    expect(await voiceover.generate(home.app, project, true)).toEqual({ media: [], narration_held: true });
    narrationHold.clear(home.home, project);
    expect(narrationHold.held(home.home, project)).toBe(false);
  } finally {
    narrationHold.clear(home.home, "Held");
    home.cleanup();
  }
});
