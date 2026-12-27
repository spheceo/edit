import { afterEach, beforeEach, expect, it, vi } from "vitest";

const getScript = vi.hoisted(() => vi.fn((id: string) => Promise.resolve({ id })));
vi.mock("./api", () => ({ getScript }));

import { lastOpened, prefetchScript } from "./opened";
import type { Script } from "./types";

beforeEach(() => void vi.useFakeTimers());
afterEach(() => void vi.useRealTimers());

it("fetches the script the pointer rests on, not each it crosses, and once", async () => {
  for (const id of ["a", "b", "c"]) prefetchScript(id);
  await vi.advanceTimersByTimeAsync(1000);
  expect(getScript.mock.calls).toEqual([["c"]]);
  expect(lastOpened.get("c")).toEqual({ id: "c" });
  prefetchScript("c");
  await vi.advanceTimersByTimeAsync(1000);
  expect(getScript).toHaveBeenCalledTimes(1);
});

it("keeps the last few opened", () => {
  for (let n = 0; n < 20; n++) lastOpened.set(`s${n}`, { id: `s${n}` } as Script);
  expect(lastOpened.get("s19")).toBeDefined();
  expect(lastOpened.get("s13")).toBeUndefined();
});
