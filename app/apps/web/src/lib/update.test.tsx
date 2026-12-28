// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { UpdateStatus } from "./update";

const old: UpdateStatus = {
  current: "nightly-1", latest: "nightly-2", channel: "nightly",
  enabled: true, phase: "idle", progress: 0, error: null,
};
const installing = { ...old, phase: "downloading", progress: 0.3 };

beforeEach(() => {
  vi.resetModules();
  vi.useFakeTimers();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
});
afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

it("two headers share the first check, and its stale answer cannot undo an install", async () => {
  const { installUpdate, useUpdate, watchUpdates } = await import("./update");
  let finish!: (response: Response) => void;
  const first = new Promise<Response>((resolve) => { finish = resolve; });
  const request = vi.fn((_path: string, init?: RequestInit) =>
    init?.method === "POST" ? Promise.resolve(Response.json(installing)) : first);
  vi.stubGlobal("fetch", request);
  useUpdate.setState({ status: old });
  watchUpdates();
  watchUpdates();
  expect(request).toHaveBeenCalledTimes(1);
  await installUpdate();
  finish(Response.json(old));
  await vi.advanceTimersByTimeAsync(0);
  expect(useUpdate.getState()).toMatchObject({ from: old.current, status: installing });
});

it("a delayed remote build check cannot reset a newer update", async () => {
  const { useBuilds, useWatchBuilds, updateOn } = await import("./builds");
  const id = "laptop-123";
  useBuilds.setState({ [id]: { status: old, from: null, problem: null, at: 0, answeredAt: 0, inAt: 0 } });
  let finish!: (response: Response) => void;
  const first = new Promise<Response>((resolve) => { finish = resolve; });
  const request = vi.fn((_path: string, init?: RequestInit) =>
    init?.method === "POST" ? Promise.resolve(Response.json(installing)) : first);
  vi.stubGlobal("fetch", request);
  const root = createRoot(document.createElement("div"));
  function Header() {
    useWatchBuilds([id]);
    return null;
  }
  try {
    await act(async () => root.render(<Header />));
    expect(request).toHaveBeenCalledTimes(1);
    await updateOn(id);
    finish(Response.json(old));
    await vi.advanceTimersByTimeAsync(0);
    expect(useBuilds.getState()[id]).toMatchObject({ from: old.current, status: installing });
  } finally {
    await act(async () => root.unmount());
  }
});
