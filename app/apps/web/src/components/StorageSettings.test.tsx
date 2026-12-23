// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

import { StorageSettings } from "./StorageSettings";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
const calls = vi.hoisted(() => ({ here: true, storageSpace: vi.fn(), freeSpace: vi.fn(), storedExports: vi.fn(), toastError: vi.fn() }));
vi.mock("../lib/api", () => ({ api: { storageSpace: calls.storageSpace, freeSpace: calls.freeSpace, storedExports: calls.storedExports } }));
vi.mock("../lib/files", () => ({ onThisMac: () => calls.here, showInFinder: vi.fn() }));
vi.mock("../lib/store", () => ({ useEditor: { getState: () => ({ toastError: calls.toastError }) } }));
vi.mock("./Logo", () => ({ Loader: () => null }));

let node: HTMLDivElement;
let root: Root;
beforeEach(() => {
  calls.here = true;
  calls.storedExports.mockResolvedValue({ exports: [], free: null });
  node = document.createElement("div");
  document.body.append(node);
  root = createRoot(node);
});
afterEach(() => {
  act(() => root.unmount());
  node.remove();
  vi.resetAllMocks();
});
const show = () => act(async () => root.render(<StorageSettings />));
const button = () => [...node.querySelectorAll("button")].find((one) => one.textContent?.includes("Free up space"))!;
const said = () => node.querySelector('[role="status"]')!.textContent;

it("says about how much can be freed, frees it, then says what was", async () => {
  calls.storageSpace.mockResolvedValue({ bytes: 5_000_000_000, free: 10_000_000_000 });
  calls.freeSpace.mockResolvedValue({ bytes: 4_000_000_000, free: 14_000_000_000 });
  await show();
  expect(said()).toMatch(/^About .+ can be freed · .+ free on the disk$/);
  expect(button().disabled).toBe(false);
  await act(async () => button().click());
  expect(calls.freeSpace).toHaveBeenCalledTimes(1);
  expect(said()).toMatch(/^Freed .+ · .+ free on the disk$/);
  expect(button().disabled).toBe(true);
});

it("has nothing to press when there's nothing to free, or it couldn't look", async () => {
  calls.storageSpace.mockResolvedValue({ bytes: 0, free: 10_000_000_000 });
  await show();
  expect(said()).toContain("Nothing to free up");
  expect(button().disabled).toBe(true);
  act(() => root.unmount());
  root = createRoot(node);
  calls.storageSpace.mockRejectedValue(new Error("offline"));
  await show();
  expect(said()).toBe("Couldn't check");
  expect(button().disabled).toBe(true);
});

it("keeps the offer when freeing fails", async () => {
  calls.storageSpace.mockResolvedValue({ bytes: 5_000_000_000, free: null });
  calls.freeSpace.mockRejectedValue(new Error("busy"));
  await show();
  await act(async () => button().click());
  expect(calls.toastError).toHaveBeenCalled();
  expect(said()).toMatch(/^About/);
  expect(button().disabled).toBe(false);
});

it("isn't there from another device", async () => {
  calls.here = false;
  await show();
  expect(node.innerHTML).toBe("");
  expect(calls.storageSpace).not.toHaveBeenCalled();
});
