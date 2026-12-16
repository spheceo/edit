// @vitest-environment happy-dom
// A reopened import's clock counts from when it really began (Astra, Nov 18), and what it's doing is said once.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ImportScreen } from "../import-screen";
import type { ImportProgress } from "../types";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
delete (Element.prototype as { animate?: unknown }).animate;

let root: Root | null = null;
afterEach(() => {
  act(() => root?.unmount());
  root = null;
  document.body.innerHTML = "";
  vi.useRealTimers();
});

function show(item: ImportProgress & { movedAt?: number; retryAt?: number; queued?: boolean }, onLeave: () => void = () => {}) {
  const container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  act(() => root!.render(<ImportScreen item={item} onLeave={onLeave} />));
}

const item = (extra: Partial<ImportProgress & { movedAt: number; retryAt: number; queued: boolean }>): ImportProgress & { movedAt?: number; retryAt?: number; queued?: boolean } => ({ id: "s1", title: "A case", stage: "transcribing", percent: 60, detail: "Transcribing 3 of 9 recordings", ...extra });

describe("ImportScreen", () => {
  it("opened twelve minutes into an import: Running for counts from its start, and the detail shows once", () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date("2026-11-18T12:00:00Z"));
    show(item({ startedAt: Date.now() - 12 * 60_000 - 5_000 }));
    expect(document.body.textContent).toContain("Running for 12 min 05 s");
    expect(document.body.textContent?.split("Transcribing 3 of 9 recordings").length).toBe(2);
  });

  it("no start known: no clock at all", () => {
    show(item({}));
    expect(document.body.textContent).not.toContain("Running for");
  });

  it("Stop ends the import without deleting the script, then leaves for Home (#202)", async () => {
    const asked: [string, string][] = [];
    vi.stubGlobal("fetch", vi.fn(async (path: string, init?: RequestInit) => {
      asked.push([init?.method ?? "GET", path]);
      return new Response(JSON.stringify({ stopped: true, import: true, claude: false }), { status: 200 });
    }));
    const onLeave = vi.fn();
    show(item({ queued: true, stage: "Queued", percent: 0, detail: "Waiting for one of the 3 imports running to finish: 1st in line." }), onLeave);
    expect(document.body.textContent).toContain("1st in line");
    const stop = [...document.querySelectorAll("button")].find((button) => button.textContent === "Stop")!;
    await act(async () => stop.click());
    expect(asked).toEqual([["POST", "/api/script/scripts/s1/stop"]]);
    expect(onLeave).toHaveBeenCalled();
    vi.unstubAllGlobals();
  });

  it("nothing moved for five minutes: the clock gives way to since when (Nov 20)", () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date("2026-11-20T12:00:00Z"));
    show(item({ startedAt: Date.now() - 40 * 60_000, movedAt: Date.now() - 6 * 60_000 }));
    expect(document.body.textContent).not.toContain("Running for");
    expect(document.body.textContent).toContain("Nothing has come in since");
  });
});
