// Effects brought down from V2's cloud a few projects at a time (effects.ts `bringTurn`, Dec 2, #26: kenobi's start
// asked every project's effects at once, 441 Convex queries and 472 downloads in ten seconds on an 8 GB Mac), never
// holding back a project someone is working on here.

import { expect, test } from "bun:test";

import * as effects from "../src/effects.ts";
import * as opened from "../src/opened.ts";
import { fixtureHome } from "./helpers/home.ts";

test("projects' effects come down two projects at a time, and one worked on here never waits", async () => {
  const { app, cleanup } = fixtureHome("bring-turns");
  try {
    const first = await effects.bringTurn(app, "p-idle-1");
    const second = await effects.bringTurn(app, "p-idle-2");
    let third: (() => void) | null = null;
    const waiting = effects.bringTurn(app, "p-idle-3").then((ended) => (third = ended));
    await Bun.sleep(50);
    expect(third).toBeNull();
    // Someone opens a project: its turn is at once, beside the two.
    opened.workedOn("p-open");
    const open = await Promise.race([effects.bringTurn(app, "p-open"), Bun.sleep(500).then(() => null)]);
    expect(open).not.toBeNull();
    // One ends: the one waiting goes.
    first();
    await waiting;
    expect(third).not.toBeNull();
    second();
    third!();
    open!();
  } finally {
    cleanup();
  }
});
