// @vitest-environment happy-dom
// The farm's tasks in Home's Exports view (FarmTasks.tsx): what shows (going,
// a failure for a day, done for an hour), the words for where each is, and
// Cancel; nothing at all when there's nothing, or the farm can't be read.

import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

import { api, type FarmTask } from "../lib/api";
import { FarmTasks, shown, words } from "./FarmTasks";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const task = (over: Partial<FarmTask>): FarmTask => ({
  taskId: "t1",
  shortId: "abcde",
  kind: "export",
  projectId: "p1",
  projectName: "Cops Find",
  what: "Export",
  state: "running",
  machine: "Studio",
  progress: 0.4,
  step: null,
  why: null,
  error: null,
  createdAt: 1,
  endedAt: null,
  chunks: null,
  ...over,
});

describe("the list's rows", () => {
  it("going first, then a failure for a day and a done one for an hour; cancelled ones never", () => {
    const now = 10 * 3600_000;
    const rows = shown(
      [
        task({ taskId: "done-old", state: "done", endedAt: now - 2 * 3600_000 }),
        task({ taskId: "done", state: "done", endedAt: now - 60_000 }),
        task({ taskId: "failed", state: "failed", endedAt: now - 5 * 3600_000 }),
        task({ taskId: "cancelled", state: "cancelled", endedAt: now - 1 }),
        task({ taskId: "queued", state: "queued", createdAt: 5 }),
        task({ taskId: "running", createdAt: 2 }),
      ],
      now,
    );
    expect(rows.map((t) => t.taskId)).toEqual(["running", "queued", "done", "failed"]);
  });

  it("says where each is: its machine, its chunks' machines, why it waits, the link it made", () => {
    expect(words(task({})).line).toBe("on Studio");
    expect(words(task({ chunks: { total: 12, done: 3, running: 9, machines: 9 }, step: "3 of 12 chunks" })).line).toBe("3 of 12 chunks on 9 machines · 3 of 12 chunks");
    expect(words(task({ state: "queued", why: "Waiting: Studio is on battery." })).line).toBe("Waiting: Studio is on battery.");
    expect(words(task({ state: "placed" })).line).toBe("Next on Studio");
    expect(words(task({ kind: "agent", what: "tighten the intro" })).title).toBe("Cops Find: tighten the intro");
    expect(words(task({ kind: "review", state: "done", result: JSON.stringify({ url: "https://feedback.spheceo.com/r/1" }) }))).toEqual({ title: "Cops Find · Review link", line: "Done on Studio", link: "https://feedback.spheceo.com/r/1" });
  });
});

describe("the list", () => {
  let root: Root | null = null;
  afterEach(() => {
    act(() => root?.unmount());
    root = null;
    document.body.innerHTML = "";
    vi.restoreAllMocks();
  });

  const mount = async () => {
    const host = document.createElement("div");
    document.body.append(host);
    root = createRoot(host);
    await act(async () => root!.render(<FarmTasks />));
    await act(async () => {});
    return host;
  };

  it("shows nothing when the farm has nothing, or can't be read", async () => {
    vi.spyOn(api, "farmTasks").mockRejectedValue(new Error("Sign in to Edit first."));
    expect((await mount()).textContent).toBe("");
  });

  it("Cancel cancels it", async () => {
    vi.spyOn(api, "farmTasks").mockResolvedValue([task({})]);
    const cancel = vi.spyOn(api, "cancelFarmTask").mockResolvedValue({ state: "cancelled" });
    const host = await mount();
    expect(host.textContent).toContain("Cops Find · Export");
    expect(host.textContent).toContain("40% · on Studio");
    const button = [...host.querySelectorAll("button")].find((one) => one.textContent === "Cancel")!;
    await act(async () => button.click());
    expect(cancel).toHaveBeenCalledWith("t1");
    expect(host.textContent).not.toContain("Cops Find");
  });
});
