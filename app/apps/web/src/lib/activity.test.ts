// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { retryActivity, watchActivity } from "./activity";
import { navigate } from "./route";
import { watchSeen } from "./seen";

const NOW = 1_800_000_000_000;
const stop: (() => void)[] = [];
const marks: unknown[] = [];
const server = vi.fn(async (path: string, init: RequestInit) => {
  if (path === "/api/activity") marks.push(JSON.parse(String(init.body)));
  return { ok: true, json: async () => ({ ok: true }) };
});

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(NOW);
  vi.stubGlobal("fetch", server);
  navigate("/", true);
});

afterEach(() => {
  stop.splice(0).forEach((undo) => undo());
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  vi.useRealTimers();
  localStorage.clear();
  marks.length = 0;
});

describe("team storage activity", () => {
  it("counts one loaded entry, never listing, navigation alone, read receipts, remounts or idle time", async () => {
    stop.push(watchSeen());
    navigate("/p/did-not-load");
    navigate("/");
    navigate("/p/p-real");
    expect(marks).toEqual([]);
    watchActivity("edit:p-real")();
    stop.push(watchActivity("edit:p-real"));
    document.dispatchEvent(new Event("pointerdown"));
    await vi.advanceTimersByTimeAsync(12 * 60_000);
    navigate("/");
    expect(marks).toEqual([{ event: "open", key: "edit:p-real", at: NOW }]);
  });

  it("only counts a hidden script once it is visible and still the destination", () => {
    const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(true);
    navigate("/scripts/ab12");
    stop.push(watchActivity("script:ab12"));
    expect(marks).toEqual([]);
    navigate("/scripts/ab13");
    stop.push(watchActivity("script:ab13"));
    hidden.mockReturnValue(false);
    document.dispatchEvent(new Event("visibilitychange"));
    document.dispatchEvent(new Event("visibilitychange"));
    expect(marks).toEqual([{ event: "open", key: "script:ab13", at: NOW }]);
  });

  it("ignores a restored page until real work, throttles bursts, and ignores work after leaving", () => {
    navigate("/p/restored", true);
    const listeners = vi.spyOn(document, "addEventListener");
    stop.push(watchActivity("edit:restored"));
    const work = listeners.mock.calls.find(([event]) => event === "keydown")![1] as EventListener;
    work({ isTrusted: false } as Event);
    expect(marks).toEqual([]);
    work({ isTrusted: true } as Event);
    work({ isTrusted: true } as Event);
    vi.advanceTimersByTime(60_000);
    work({ isTrusted: true } as Event);
    navigate("/");
    vi.advanceTimersByTime(60_000);
    work({ isTrusted: true } as Event);
    expect(marks).toEqual([NOW, NOW + 60_000].map((at) => ({ event: "work", key: "edit:restored", at })));
  });

  it("retries a failed delivery with its original timestamp and stops once accepted", async () => {
    server.mockRejectedValueOnce(new Error("offline"));
    navigate("/p/p-5");
    stop.push(watchActivity("edit:p-5"));
    await vi.advanceTimersByTimeAsync(60_000);
    stop.push(retryActivity());
    await vi.advanceTimersByTimeAsync(6 * 60_000);
    window.dispatchEvent(new Event("online"));
    expect(marks).toEqual([{ event: "open", key: "edit:p-5", at: NOW }]);
    expect(localStorage.length).toBe(0);
  });
});
