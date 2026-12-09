import { afterEach, expect, test } from "bun:test";

import { browserBudget, browserUse, resetBrowserSlots, takeBrowser, tryBrowser, watchBrowser, whenWaited } from "../src/browser_slots.ts";

afterEach(() => resetBrowserSlots());

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

test("the machine-wide browser budget follows memory and cores, bounded at both ends", () => {
  const gb = 2 ** 30;
  expect(browserBudget(8, 8 * gb)).toBe(2);
  expect(browserBudget(16, 16 * gb)).toBe(4);
  expect(browserBudget(32, 32 * gb)).toBe(6);
  expect(browserBudget(64, 64 * gb)).toBe(8);
  expect(browserBudget(32, 8 * gb)).toBe(2);
  expect(browserBudget(4, 64 * gb)).toBe(2);
});

test("browser starts across features share one ceiling, waiting FIFO until a browser process ends", async () => {
  resetBrowserSlots({ budget: () => 2 });
  const render = await takeBrowser("Rendering an effect");
  const look = await takeBrowser("Looking at an effect");
  expect(tryBrowser("A thumbnail")).toBeNull();
  let evidence: unknown = null;
  let thumbnail: unknown = null;
  void takeBrowser("Evidence capture").then((lease) => (evidence = lease));
  void takeBrowser("Drawing a thumbnail").then((lease) => (thumbnail = lease));
  await settle();
  expect(evidence).toBeNull();
  expect(thumbnail).toBeNull();
  expect(browserUse().waiting.map((one) => one.what)).toEqual(["Evidence capture", "Drawing a thumbnail"]);
  let exitedResolve: (code: number) => void = () => {};
  const child = { exited: new Promise<number>((resolve) => (exitedResolve = resolve)) };
  watchBrowser(child, render);
  exitedResolve(0);
  await child.exited;
  await settle();
  expect(evidence).not.toBeNull();
  expect(thumbnail).toBeNull();
  look.release();
  await settle();
  expect(thumbnail).not.toBeNull();
});

test("leases release once even when both the caller and the browser exit path release them", async () => {
  resetBrowserSlots({ budget: () => 1 });
  const first = await takeBrowser("one");
  first.release();
  first.release();
  const second = await takeBrowser("two");
  expect(browserUse().active.map((one) => one.what)).toEqual(["two"]);
  second.release();
  expect(browserUse().active).toEqual([]);
});

test("a wait never outlasts idle browsers kept warm: a wait asks their owner to close them, and a render's spare pages never wait (Dec 9: a 2-browser Mac sat an hour)", async () => {
  resetBrowserSlots({ budget: () => 2 });
  // Two kept looks, idle: their Chromes close when asked, and their exits give the leases back.
  const idle = [await takeBrowser("Looking at an effect"), await takeBrowser("Looking at an effect")];
  let asked = 0;
  whenWaited(() => {
    asked += 1;
    for (const one of idle.splice(0)) one.release();
  });
  // A render's first page waits, and is let in as the idle looks go.
  const first = await takeBrowser("Rendering an effect");
  expect(asked).toBe(1);
  // Its second, a spare: there's room for it now; a third isn't, and it never waits on its own pages.
  const second = tryBrowser("Rendering an effect");
  expect(second).not.toBeNull();
  expect(tryBrowser("Rendering an effect")).toBeNull();
  expect(browserUse().waiting).toEqual([]);
  first.release();
  second!.release();
});
