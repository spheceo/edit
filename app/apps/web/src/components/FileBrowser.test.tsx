// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { FileBrowser } from "./FileBrowser";
import { workKey } from "../lib/account";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
delete (Element.prototype as { animate?: unknown }).animate;

const mocks = vi.hoisted(() => ({
  browse: vi.fn(async () => ({ path: "/remote", entries: [], places: [] })),
  transfer: vi.fn(),
  close: vi.fn(),
  adopt: vi.fn(),
  toast: vi.fn(),
  problem: vi.fn(),
}));

vi.mock("../lib/devices", async (original) => ({ ...(await original<typeof import("../lib/devices")>()), selected: "mini-12345" }));
vi.mock("../lib/api", () => ({ api: { browse: mocks.browse }, useMachine: () => "Studio" }));
vi.mock("../lib/store", () => ({
  clientId: "browser",
  useEditor: { getState: () => ({ project: { id: "p1" }, rev: 1, adopt: mocks.adopt, toast: mocks.toast, toastError: mocks.problem }) },
}));
vi.mock("../lib/transfer", () => ({ transferFile: mocks.transfer }));

let root: Root;
const first = new File(["one"], "first.png");
const second = new File(["two"], "second.mov");

beforeEach(async () => {
  localStorage.setItem("edit.lastFolder", "/local/private");
  root = createRoot(document.createElement("div"));
  await act(async () => root.render(<FileBrowser open onClose={mocks.close} />));
});
afterEach(() => {
  act(() => root.unmount());
  vi.clearAllMocks();
  localStorage.clear();
});

describe("import on another computer", () => {
  it("keeps folder paths on that machine and sends picked files in timeline order", async () => {
    expect(mocks.browse).toHaveBeenCalledWith(undefined);
    expect(localStorage.getItem(workKey("edit.lastFolder"))).toBe("/remote");
    expect(localStorage.getItem("edit.lastFolder")).toBe("/local/private");
    expect(document.body.textContent).toContain("On Studio");
    const input = document.querySelector<HTMLInputElement>('input[type="file"]')!;
    const open = vi.spyOn(input, "click");
    act(() => [...document.querySelectorAll("button")].find((b) => b.textContent === "From this computer")!.click());
    expect(open).toHaveBeenCalledOnce();
    mocks.transfer.mockResolvedValueOnce({ added: ["one"], rev: 2, project: { id: "p1", clips: [{ media: "one" }] } })
      .mockResolvedValueOnce({ added: ["two"], rev: 3, project: { id: "p1", clips: [{ media: "one" }, { media: "two" }] } });
    Object.defineProperty(input, "files", { value: [first, second] });
    await act(async () => { input.dispatchEvent(new Event("change", { bubbles: true })); });
    expect(mocks.transfer.mock.calls.map(([path, query, file, , , machine]) => [path, query.get("name"), file, query.get("place"), query.has("chat"), machine])).toEqual([
      ["/api/projects/p1", first.name, first, "true", false, "mini-12345"],
      ["/api/projects/p1", second.name, second, "true", false, "mini-12345"],
    ]);
    expect(mocks.adopt).toHaveBeenLastCalledWith(3, { id: "p1", clips: [{ media: "one" }, { media: "two" }] });
    expect(mocks.toast).not.toHaveBeenCalled();
    expect(mocks.close).toHaveBeenCalledOnce();
  });

  it("reports an older receiver keeping the upload in Media, without importing twice", async () => {
    mocks.transfer.mockResolvedValueOnce({ added: ["one"], rev: 2, project: { id: "p1", clips: [] } });
    const input = document.querySelector<HTMLInputElement>('input[type="file"]')!;
    Object.defineProperty(input, "files", { value: [first] });
    await act(async () => { input.dispatchEvent(new Event("change", { bubbles: true })); });
    expect(mocks.transfer).toHaveBeenCalledOnce();
    expect(mocks.toast).toHaveBeenCalledWith(expect.stringContaining("Imported to Media"));
    expect(mocks.close).toHaveBeenCalledOnce();
  });

  it("takes a drop here only, shows its progress and cancels the remaining files", async () => {
    const chat = vi.fn();
    window.addEventListener("drop", chat);
    try {
      mocks.transfer.mockImplementationOnce((_, __, ___, progress, signal) => new Promise((_, reject) => {
        progress(1);
        signal.addEventListener("abort", () => reject(signal.reason));
      }));
      const drop = new Event("drop", { bubbles: true, cancelable: true });
      Object.defineProperty(drop, "dataTransfer", { value: { files: [first, second] } });
      const place = document.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
      act(() => place.click());
      await act(async () => { place.dispatchEvent(drop); });
      expect(chat).not.toHaveBeenCalled();
      expect(mocks.transfer.mock.calls[0][1].has("place")).toBe(false);
      expect(document.querySelector('[role="status"]')?.textContent).toContain("33% · 1/2 · first.png");
      await act(async () => [...document.querySelectorAll("button")].find((b) => b.textContent === "Cancel")!.click());
      expect(mocks.transfer.mock.calls[0][4].aborted).toBe(true);
      expect(mocks.transfer).toHaveBeenCalledOnce();
      expect(mocks.problem).not.toHaveBeenCalled();
      expect(mocks.close).toHaveBeenCalledOnce();
    } finally {
      window.removeEventListener("drop", chat);
    }
  });
});
