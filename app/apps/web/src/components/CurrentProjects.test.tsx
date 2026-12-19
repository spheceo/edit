// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

import { currentProjects, type CurrentProject } from "../lib/current-projects";
import { useSeen } from "../lib/seen";
import { CurrentProjects } from "./CurrentProjects";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
delete (Element.prototype as { animate?: unknown }).animate;

const edit = (at: number): CurrentProject => ({
  key: `edit:${at}`, title: `Edit ${at}`, mine: true, at, kind: "Edit", open: vi.fn(),
});

afterEach(() => {
  vi.useRealTimers();
  useSeen.setState({ on: false, seen: {} });
});

describe("Current projects", () => {
  it("keeps running work and recent visits across channels, and searches beyond the five", () => {
    const rows = Array.from({ length: 8 }, (_, i) => edit(i));
    rows[0]!.running = "Agent editing";
    rows[1]!.mine = false;
    rows[7]!.mine = false;
    const seen = { "edit:1": 12 };
    expect(currentProjects(rows, seen, "").map(row => row.at)).toEqual([0, 1, 6, 5, 4]);
    expect(currentProjects(rows, seen, "edit 7")).toEqual([rows[7]]);
  });

  it("keeps New independent of activity, and previews without opening or marking read", () => {
    vi.useFakeTimers();
    const element = document.createElement("div");
    document.body.append(element);
    const root = createRoot(element);
    const row = { ...edit(1), running: "Agent editing", finished: 15, excerpt: "Cutting the intro" };
    useSeen.setState({ on: true, seen: {} });
    try {
      act(() => root.render(<CurrentProjects rows={[row]} query="" />));
      const button = element.querySelector("button")!;
      expect(button.textContent).toContain("New");
      expect(button.textContent).toContain("Agent editing");
      act(() => { button.dispatchEvent(new PointerEvent("pointerover", { bubbles: true, pointerType: "mouse" })); });
      act(() => { vi.advanceTimersByTime(250); });
      expect(element.textContent).toContain("Cutting the intro");
      expect(row.open).not.toHaveBeenCalled();
      expect(useSeen.getState().seen).toEqual({});
      act(() => root.render(<CurrentProjects rows={[{ ...row, running: undefined }]} query="" />));
      expect(button.textContent).toContain("Agent finished");
      expect(button.textContent).toContain("New");
      act(() => button.click());
      expect(row.open).toHaveBeenCalledOnce();
      act(() => useSeen.setState({ seen: { "edit:1": 16 } }));
      expect(button.textContent).not.toContain("New");
      expect(button.textContent).not.toContain("Agent finished");
    } finally {
      act(() => root.unmount());
      element.remove();
    }
  });
});
