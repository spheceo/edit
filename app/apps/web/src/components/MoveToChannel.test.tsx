// @vitest-environment happy-dom
// Home's ⋯ on a V1 edit with Edit V2 on: "Move to a channel…", the channel
// picked as New edit picks one, the server asked, and the row's Channel
// column then the channel's (MoveToChannel.tsx; the server's channel_move.ts).
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
delete (Element.prototype as { animate?: unknown }).animate;

const mocks = vi.hoisted(() => ({ request: vi.fn() }));

vi.mock("../lib/api", async () => {
  const actual = await vi.importActual<typeof import("../lib/api")>("../lib/api");
  return { ...actual, request: (...args: unknown[]) => mocks.request(...args) };
});

import { useChannels, type Channel } from "../lib/channels";
import type { ProjectSummary } from "../lib/types";
import { Category } from "./HomeTable";
import { moveItem, MoveToChannel } from "./MoveToChannel";
import { ProjectPreparation } from "./ProjectPreparation";

const CHANNEL = { key: "ch-cuffed", youtubeId: "UC1", handle: "cuffed", title: "Cuffed & Caught", description: "", avatar: null, banner: null, subscribers: 1, videos: 1, views: 1, narration: null, compilation: true, lanes: { ideas: "", thumbnails: "", script: "", edit: "" }, at: 0 } as Channel;
const V1 = { id: "p1", name: "Mom Sentenced", style: "courtroom", modified_ms: 0, duration_frames: 300, fps: 30, clips: 12 } as unknown as ProjectSummary;

let root: Root | null = null;
let container: HTMLDivElement | null = null;

function render(node: React.ReactNode) {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  act(() => root!.render(node));
}

function button(text: string): HTMLButtonElement {
  const found = Array.from(document.querySelectorAll("button")).find((one) => (one.textContent ?? "").trim() === text || (one.textContent ?? "").includes(text));
  if (!found) throw new Error(`no button ${text}: ${Array.from(document.querySelectorAll("button")).map((one) => one.textContent).join(" | ")}`);
  return found;
}

it("prepares a script before opening it, and asks once if the server needs its channel", async () => {
  mocks.request.mockImplementation(async (method: string, _path: string, body?: { channel?: string }) => {
    if (method === "GET") return { channels: [CHANNEL], groups: [], teacher: false };
    return { state: body?.channel === CHANNEL.key ? "ready" : "choose-channel" };
  });
  const onReady = vi.fn();
  render(<ProjectPreparation id="a1" lane="script" onReady={onReady} />);
  expect(container!.textContent).toContain("Preparing your project…");
  await flush();
  expect(container!.textContent).toContain("Choose a channel for this script");
  expect(onReady).not.toHaveBeenCalled();
  act(() => button("Cuffed & Caught").click());
  await act(async () => button("Continue").click());
  expect(mocks.request).toHaveBeenLastCalledWith("POST", "/api/script/scripts/a1/prepare", { channel: CHANNEL.key });
  expect(onReady).toHaveBeenCalledOnce();
});

async function flush() {
  await act(async () => {
    for (let i = 0; i < 4; i++) await Promise.resolve();
  });
}

beforeEach(() => {
  mocks.request.mockReset();
  useChannels.setState({ channels: [CHANNEL], groups: [], teacher: false, failed: null });
});

afterEach(() => {
  act(() => root?.unmount());
  container?.remove();
  root = null;
  container = null;
  document.body.innerHTML = "";
});

describe("Move to a channel", () => {
  it("is offered for an unassigned edit, and never for one on a channel or one that can't open", () => {
    const open = vi.fn();
    expect(moveItem(V1, open).map((one) => ("label" in one ? one.label : ""))).toEqual(["Move to a channel…"]);
    expect(moveItem({ ...V1, channel: "ch-cuffed" }, open)).toEqual([]);
    expect(moveItem({ ...V1, problem: "unreadable" }, open)).toEqual([]);
    const [item] = moveItem(V1, open);
    (item as { onSelect: () => void }).onSelect();
    expect(open).toHaveBeenCalledOnce();
  });

  it("picks a channel as New edit does, asks the server, and the row then shows the channel", async () => {
    mocks.request.mockResolvedValue({ project: { id: "p1", channel: "ch-cuffed", rev: 4 } });
    const onMoved = vi.fn();
    const onClose = vi.fn();
    useChannels.setState({ channels: [CHANNEL, { ...CHANNEL, key: "ch-ted", title: "Inspector Ted" }] });
    render(<MoveToChannel project={V1} open onClose={onClose} onMoved={onMoved} />);
    expect(button("Move").disabled).toBe(true);
    act(() => button("Cuffed & Caught").click());
    expect(button("Move").disabled).toBe(false);
    await act(async () => button("Move").click());
    await flush();
    expect(mocks.request).toHaveBeenCalledWith("POST", "/api/channels/ch-cuffed/projects/p1");
    expect(onMoved).toHaveBeenCalledOnce();
    expect(onClose).toHaveBeenCalledOnce();
    // The row's Channel column: the niche before, the channel after (its summary as Home reads it again).
    act(() => root!.render(<Category style="courtroom" />));
    expect(container!.textContent).toBe("Courtroom");
    act(() => root!.render(<Category style="courtroom" channel="ch-cuffed" />));
    expect(container!.querySelector('[role="cell"]')!.getAttribute("title")).toBe("Cuffed & Caught");
  });

  // Dec 17: a teammate on one channel read its unpicked tile as a label, and the dialog's button stayed off.
  it("picks the only channel by itself, and it stays picked when clicked", () => {
    render(<MoveToChannel project={V1} open onClose={() => {}} onMoved={() => {}} />);
    expect(button("Move").disabled).toBe(false);
    expect(button("Cuffed & Caught").getAttribute("aria-pressed")).toBe("true");
    act(() => button("Cuffed & Caught").click());
    expect(button("Move").disabled).toBe(false);
  });

  it("says why when the server refuses, and leaves it as it was", async () => {
    mocks.request.mockRejectedValue(new Error("An export is under way on this edit: move it once it's done."));
    const onMoved = vi.fn();
    render(<MoveToChannel project={V1} open onClose={() => {}} onMoved={onMoved} />);
    act(() => button("Cuffed & Caught").click());
    await act(async () => button("Move").click());
    await flush();
    expect(document.body.textContent).toContain("An export is under way on this edit: move it once it's done.");
    expect(onMoved).not.toHaveBeenCalled();
  });
});
