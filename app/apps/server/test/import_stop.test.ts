// A script deleted mid-import stops all of its import (Nov 29, the Air: three compilations deleted mid-import went on
// downloading and encoding for two hours beside the three made again in their place). Its downloads and pieces run in
// lanes the fiber's interruption doesn't reach, and each step they start reads the import's signal as it starts: once
// stopped, that signal stays aborted, where it used to be none at all (no import held the folder any more).

import { expect, test } from "bun:test";

import { Effect } from "effect";

import { runtime } from "../src/effect/runtime.ts";
import * as imports from "../src/writer/imports.ts";

test("a stopped import's steps keep seeing it stopped, and one that ended by itself leaves none behind", async () => {
  const stoppedId = "import-stop-a";
  imports.lifecycle.held(stoppedId, runtime.runFork(Effect.never));
  const during = imports.lifecycle.signalIn(`/data/scripts/${stoppedId}`);
  expect(during?.aborted).toBe(false);

  expect(await imports.stop(stoppedId)).toBe(true);
  expect(during?.aborted).toBe(true);
  // A step its abandoned work starts after the stop: refused, not run with no signal.
  expect(imports.lifecycle.signalIn(`/data/scripts/${stoppedId}`)?.aborted).toBe(true);

  // An import that finished: nothing kept, so a video tried again later by itself (missing.ts) runs as it did.
  const doneId = "import-stop-b";
  const fiber = runtime.runFork(Effect.void);
  imports.lifecycle.held(doneId, fiber);
  await runtime.runPromise(Effect.promise(() => new Promise((resolve) => setTimeout(resolve, 10))));
  expect(imports.lifecycle.signalIn(`/data/scripts/${doneId}`)).toBeUndefined();
});
