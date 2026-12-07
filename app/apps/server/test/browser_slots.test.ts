import { afterEach, expect, test } from "bun:test";

import { browserBudget, browserUse, resetBrowserSlots, takeBrowser, tryBrowser, watchBrowser } from "../src/browser_slots.ts";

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
