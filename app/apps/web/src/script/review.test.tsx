// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import { ReviewDialog } from "./review";
import type { Script } from "./types";

vi.mock("./can", () => ({ useGrants: () => ({ shares: true }) }));
vi.mock("./ui", () => ({ Dialog: () => null, Icon: () => null }));
vi.mock("./docs-dialog", () => ({ makeDoc: vi.fn() }));
vi.mock("../lib/clipboard", () => ({ copyText: vi.fn() }));

it("a late failure from a previous share cannot end the new one or keep polling after completion", async () => {
  vi.useFakeTimers();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const replies: Array<(response: Response) => void> = [];
  vi.stubGlobal("fetch", (url: string) => url.endsWith("/audit")
    ? Promise.resolve(Response.json({ flags: [] }))
    : new Promise<Response>((resolve) => replies.push(resolve)));
  const root = createRoot(document.createElement("div"));
  const changed = vi.fn();
  const refresh = vi.fn();
  const show = (startedAt: number) => act(async () => root.render(
    <ReviewDialog open script={{ id: "s", revision: 1, sharing: { startedAt } } as Script}
      approved={null} busy={false} onClose={() => {}} onChange={changed} onRefresh={refresh} />,
  ));
  try {
    await show(1);
    await show(2);
    await act(async () => replies[0]!(Response.json({ id: "s", shareFailed: { at: 1, error: "old" } })));
    expect(changed).not.toHaveBeenCalled();
    expect(replies).toHaveLength(2);
    await act(async () => { await vi.advanceTimersByTimeAsync(4_500); });
    expect(replies).toHaveLength(2);
    await act(async () => replies[1]!(Response.json({ id: "s", review: { url: "link", version: 3 } })));
    expect(changed).toHaveBeenCalledTimes(1);
    expect(changed.mock.calls[0]![0].review.version).toBe(3);
    await act(async () => { await vi.advanceTimersByTimeAsync(4_500); });
    expect(replies).toHaveLength(2);
    expect(refresh).toHaveBeenCalledTimes(1);
  } finally {
    await act(async () => root.unmount());
    vi.unstubAllGlobals();
    vi.useRealTimers();
  }
});
