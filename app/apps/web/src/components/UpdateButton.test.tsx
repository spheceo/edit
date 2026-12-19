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

it("shows the available nightly on Home, Edits, Scripts, Exports and when opening work", async () => {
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
  vi.stubGlobal("fetch", vi.fn(async (path: string) => {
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
    expect(homeHeader().querySelector("h1")?.firstChild?.textContent).toBe(page);
    expect(homeHeader().textContent).toContain("Low memory");
    expect(homeHeader().contains(button())).toBe(true);
    expect(button()?.textContent).toBe("Update to nightly-147");
  };
  try {
    await act(async () => root.render(<Home />));
    expect(button()).toBeNull();

    update.latest = "nightly-147";
    await act(async () => vi.advanceTimersByTimeAsync(60_000));
    expectHomeOffer("Current projects");
    for (const page of ["Edits", "Scripts", "Exports"]) {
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
