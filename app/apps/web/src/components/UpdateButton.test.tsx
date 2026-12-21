// @vitest-environment happy-dom
// A nightly appears in the main headers on the next status poll, even beside Low memory.
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";

import { IdeaScreen } from "../ideas/page";
import { ScriptMode } from "../script/script-mode";
import { ThumbnailScreen } from "../thumbnails/page";
import type { UpdateStatus } from "../lib/update";
import { Home } from "./Home";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
delete (Element.prototype as { animate?: unknown }).animate;

vi.mock("../lib/store", async (original) => ({
  ...await original<typeof import("../lib/store")>(),
  connectEvents: () => {},
}));

it("offers the nightly across screens and reloads only when the new build answers", async () => {
  const update: UpdateStatus = {
    current: "nightly-146", latest: null, enabled: true, channel: "nightly",
    phase: "idle", progress: 0, error: null,
  };
  const replies: Record<string, unknown> = {
    "/api/update": update,
    "/api/memory": { low: true },
    "/api/later": { entries: [] },
    "/api/projects": { projects: [] },
    "/api/projects/status": {},
    "/api/cloud/projects": { projects: [] },
    "/api/script/handoff": { scripts: [] },
    "/api/exports/activity": [],
    "/api/exports/list": { exports: [], viewed_ms: 0 },
  };
  const install = vi.fn();
  let offline = false;
  vi.stubGlobal("fetch", vi.fn(async (path: string, options?: RequestInit) => {
    if (path === "/api/update" && options?.method === "POST") {
      install();
      update.phase = "downloading";
      update.progress = 0.35;
    }
    if (path === "/api/update" && offline) throw new TypeError("Restarting");
    return path in replies ? Response.json(replies[path]) : Response.json({ error: "Unavailable in this test" }, { status: 404 });
  }));
  Object.defineProperty(document, "fonts", {
    configurable: true,
    value: Object.assign(new EventTarget(), { add: vi.fn() }),
  });
  vi.stubGlobal("FontFace", class {
    async load() { return this; }
  });
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue({
    measureText: () => ({ width: 120 }),
  } as unknown as ReturnType<HTMLCanvasElement["getContext"]>);
  vi.useFakeTimers();
  const container = document.createElement("div");
  document.body.append(container);
  const root = createRoot(container);
  const button = () => container.querySelector<HTMLButtonElement>('button[title^="Edit nightly-146 →"]');
  const homeHeader = () => container.querySelector("main > header")!;
  const expectHomeOffer = (page: string) => {
    expect(homeHeader().querySelector("h1 span")?.textContent).toBe(page);
    expect(homeHeader().textContent).toContain("Low memory");
    expect(homeHeader().contains(button())).toBe(true);
    expect(button()?.textContent).toBe("Update to nightly-147");
  };
  try {
    await act(async () => root.render(<Home />));
    expect(button()).toBeNull();

    update.latest = "nightly-147";
    await act(async () => vi.advanceTimersByTimeAsync(60_000));
    expectHomeOffer("Edits");
    for (const page of ["Scripts", "Exports"]) {
      const tab = [...container.querySelectorAll<HTMLButtonElement>("aside button")]
        .find((tab) => tab.querySelector("span")?.textContent === page);
      expect(tab).toBeDefined();
      await act(async () => tab!.click());
      expectHomeOffer(page);
    }

    await act(async () => root.render(<IdeaScreen id="idea" />));
    expect(button()?.textContent).toBe("Update to nightly-147");
    await act(async () => root.render(<ThumbnailScreen id="thumbnail" />));
    expect(button()?.closest("header")).toBe(container.querySelector("header"));
    expect(button()?.textContent).toBe("Update to nightly-147");
    history.replaceState(null, "", "/scripts/abc");
    await act(async () => root.render(<ScriptMode />));
    expect(button()?.closest("header")).toBe(container.querySelector("header"));
    expect(button()?.textContent).toBe("Update to nightly-147");

    const reload = vi.spyOn(location, "reload").mockImplementation(() => {});
    await act(async () => button()!.click());
    expect(button()?.textContent).toBe("Updating… 35%");
    await act(async () => button()!.click());
    expect(install).toHaveBeenCalledTimes(1);
    update.phase = "restarting";
    await act(async () => vi.advanceTimersByTimeAsync(500));
    expect(button()?.textContent).toBe("Restarting…");
    expect(reload).not.toHaveBeenCalled();

    offline = true;
    await act(async () => vi.advanceTimersByTimeAsync(1500));
    expect(button()?.textContent).toBe("Restarting…");
    expect(reload).not.toHaveBeenCalled();
    expect(install).toHaveBeenCalledTimes(1);

    offline = false;
    update.current = "nightly-147";
    update.latest = null;
    update.phase = "idle";
    await act(async () => vi.advanceTimersByTimeAsync(500));
    expect(reload).toHaveBeenCalledTimes(1);
  } finally {
    await act(async () => root.unmount());
    container.remove();
    history.replaceState(null, "", "/");
    Reflect.deleteProperty(document, "fonts");
    localStorage.clear();
    vi.useRealTimers();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  }
});
