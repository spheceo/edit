// @vitest-environment happy-dom
import { afterEach, expect, it, vi } from "vitest";
import { poll } from "./poll";

afterEach(() => {
  vi.restoreAllMocks();
  vi.useRealTimers();
});

it("skips hidden ticks and combines focus and visibility events until the read finishes", async () => {
  vi.useFakeTimers();
  const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(true);
  let finish!: (value: number) => void;
  const read = vi.fn(() => new Promise<number>((resolve) => { finish = resolve; }));
  const receive = vi.fn();
  const stop = poll(100, read, receive, { onReturn: true });
  await vi.advanceTimersByTimeAsync(300);
  expect(read).not.toHaveBeenCalled();
  hidden.mockReturnValue(false);
  document.dispatchEvent(new Event("visibilitychange"));
  window.dispatchEvent(new Event("focus"));
  await vi.advanceTimersByTimeAsync(300);
  expect(read).toHaveBeenCalledTimes(1);
  finish(7);
  await vi.advanceTimersByTimeAsync(100);
  expect(receive).toHaveBeenCalledWith(7);
  expect(read).toHaveBeenCalledTimes(2);
  stop();
  finish(8);
  window.dispatchEvent(new Event("focus"));
  await vi.advanceTimersByTimeAsync(500);
  expect(receive).toHaveBeenCalledTimes(1);
  expect(read).toHaveBeenCalledTimes(2);
});
