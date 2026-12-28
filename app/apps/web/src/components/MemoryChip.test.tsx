// @vitest-environment happy-dom
import { MotionGlobalConfig } from "motion/react";
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";

import { StatusChips } from "./MemoryChip";

it("shares the two status requests and stops polling when the last bar closes", async () => {
  const animations = MotionGlobalConfig.skipAnimations;
  MotionGlobalConfig.skipAnimations = true;
  vi.useFakeTimers();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const requests: { path: string; signal: AbortSignal; answer: (response: Response) => void }[] = [];
  vi.stubGlobal("fetch", (path: string, { signal }: RequestInit) => new Promise<Response>((answer) => {
    if (!signal) throw new Error("A status request needs a timeout");
    requests.push({ path, signal, answer });
  }));
  const host = document.createElement("div");
  const root = createRoot(host);
  const show = (count: number) => act(async () => {
    root.render(Array.from({ length: count }, (_, i) => <StatusChips key={i} />));
  });
  const advance = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
  try {
    await show(2);
    expect(requests.map(r => r.path).sort()).toEqual(["/api/memory", "/api/youtube/waiting"]);
    await show(1);
    expect(requests.every(r => !r.signal.aborted)).toBe(true);
    await show(0);
    expect(requests.every(r => r.signal.aborted)).toBe(true);
    await show(1);
    expect(requests).toHaveLength(4);
    await act(async () => {
      for (const r of requests.slice(2)) r.answer(Response.json(r.path.includes("youtube")
        ? { waiting: { count: 2, until: 10000 } }
        : { low: true, critical: true, app: { name: "Busy App", bytes: 1024 ** 3 } }));
    });
    expect(host.textContent).toContain("Waiting on YouTube");
    expect(host.textContent).toContain("Busy App is using 1.0 GB");
    // A server can still finish an old request after it was cancelled.
    await act(async () => {
      for (const r of requests.slice(0, 2)) r.answer(Response.json({ low: false, waiting: null }));
    });
    await advance(10000);
    expect(requests).toHaveLength(6);
    await act(async () => {
      for (const r of requests.slice(4)) r.answer(new Response("", { status: 503 }));
    });
    expect(host.textContent).toContain("Busy App");
    expect(host.textContent).toContain("Waiting on YouTube");
    await advance(10000);
    expect(requests).toHaveLength(8);
    await act(async () => {
      for (const r of requests.slice(6)) r.answer(Response.json({ low: false, waiting: null }));
    });
    await advance(10000);
    expect(requests).toHaveLength(10);
    await advance(5000);
    expect(requests.slice(8).every(r => r.signal.aborted)).toBe(true);
    await act(async () => {
      for (const r of requests.slice(8)) r.answer(Response.json({ low: true, waiting: null }));
    });
    expect(host.textContent).not.toContain("Low memory");
    await show(0);
    await advance(30000);
    expect(requests).toHaveLength(10);
  } finally {
    await act(async () => root.unmount());
    MotionGlobalConfig.skipAnimations = animations;
    vi.useRealTimers();
    vi.unstubAllGlobals();
  }
});
