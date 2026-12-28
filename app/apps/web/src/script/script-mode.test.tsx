// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";

import { ScriptMode } from "./script-mode";

vi.mock("./update", () => ({ UpdateButton: () => null }));

it("keeps one progress request through startup, recovery and closing the script", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.useFakeTimers();
  const reads: Array<{ finish: (response: Response) => void; signal?: AbortSignal | null }> = [];
  vi.stubGlobal("fetch", (url: string, options?: RequestInit) => {
    if (url !== "/api/script/progress") return Promise.resolve(Response.json({}, { status: 503 }));
    return new Promise<Response>((finish) => reads.push({ finish, signal: options?.signal }));
  });
  const container = document.createElement("div");
  const root = createRoot(container);
  const tick = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
  try {
    await act(async () => root.render(<ScriptMode />));
    await tick(3_200);
    expect(reads).toHaveLength(1);
    await act(async () => reads[0]!.finish(Response.json({}, { status: 503 })));
    expect(container.textContent).toContain("Starting Script mode");
    await tick(1_600);
    expect(reads).toHaveLength(2);
    await act(async () => reads[1]!.finish(Response.json([])));
    expect(container.textContent).not.toContain("Starting Script mode");
    await tick(800);
    expect(reads).toHaveLength(3);
    await act(async () => root.render(null));
    expect(reads[2]!.signal?.aborted).toBe(true);
    reads[2]!.finish(Response.json({}, { status: 503 }));
    await tick(4_000);
    expect(reads).toHaveLength(3);
  } finally {
    await act(async () => root.unmount());
    vi.useRealTimers();
    vi.unstubAllGlobals();
  }
});
