// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { Devices } from "./Devices";
import type { Device, Machine } from "../lib/devices";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
const calls = vi.hoisted(() => ({
  web: true, selected: null as Machine, directory: vi.fn(), switchMachine: vi.fn(), loadAccount: vi.fn(),
}));
vi.mock("../lib/devices", async (original) => ({
  ...(await original<typeof import("../lib/devices")>()),
  get hosted() { return calls.web; },
  get selected() { return calls.selected; },
  directory: calls.directory, switchMachine: calls.switchMachine,
}));
vi.mock("../lib/account", () => ({
  useAccount: () => ({ person: { sub: "person", email: "person@example.com" } }),
  loadAccount: calls.loadAccount,
}));
vi.mock("./ContextMenu", () => ({ toggleMenu: vi.fn() }));
vi.mock("./Logo", () => ({ Mark: () => null, Loader: () => null }));

const mini: Device = { machine: "mini-12345", name: "Mini", online: true, kind: "desktop", model: null, build: null, persistent: true };
const laptop = { ...mini, machine: "laptop-123", name: "Laptop" };
let node: HTMLDivElement;
let root: Root;

beforeEach(() => {
  calls.web = true;
  calls.selected = null;
  node = document.createElement("div");
  root = createRoot(node);
  history.replaceState(null, "", "/p/edit?frame=35#clip");
});
afterEach(() => {
  act(() => root.unmount());
  vi.resetAllMocks();
  history.replaceState(null, "", "/");
});

async function show(devices: Device[], local: Machine = null) {
  calls.directory.mockResolvedValue({ devices, local });
  await act(async () => root.render(<Devices>Workspace</Devices>));
}

describe("opening a workspace", () => {
  it("pins the single online computer in the URL before loading a web project", async () => {
    await show([mini]);
    expect(calls.switchMachine).toHaveBeenCalledWith(mini.machine, "/p/edit?frame=35#clip", true);
    expect(node.textContent).not.toContain("Workspace");
  });

  it("keeps offline links pinned until an explicit choice, and opens the other Home", async () => {
    calls.selected = mini.machine;
    await show([{ ...mini, online: false }, laptop]);
    expect(node.textContent).toContain("Mini is offline");
    expect(calls.switchMachine).not.toHaveBeenCalled();
    const buttons = [...node.querySelectorAll("button")];
    expect(buttons.find((b) => b.textContent?.includes("Mini"))?.disabled).toBe(true);
    act(() => buttons.find((b) => b.textContent?.includes("Laptop"))!.click());
    expect(calls.switchMachine).toHaveBeenCalledWith(laptop.machine, "/");
  });

  it("unblocks the original project when its computer comes back", async () => {
    calls.selected = mini.machine;
    await show([]);
    expect(node.textContent).not.toContain("Workspace");
    calls.directory.mockResolvedValue({ devices: [mini], local: null });
    await act(async () => { window.dispatchEvent(new Event("online")); });
    expect(node.textContent).toBe("Workspace");
    expect(calls.switchMachine).not.toHaveBeenCalled();
  });

  it("uses the local app for a link naming this exact computer", async () => {
    calls.web = false;
    calls.selected = mini.machine;
    const path = "/p/edit?machine=" + mini.machine + "&frame=35#clip";
    history.replaceState(null, "", path);
    await show([mini, laptop], mini.machine);
    expect(calls.switchMachine).toHaveBeenCalledWith(null, path, true);
    expect(node.textContent).not.toContain("Workspace");
  });

  it("keeps local editing available without a directory", async () => {
    calls.web = false;
    calls.directory.mockRejectedValueOnce(new Error("No network"));
    await show([]);
    expect(node.textContent).toBe("Workspace");
    expect(calls.loadAccount).not.toHaveBeenCalled();
    expect(calls.switchMachine).not.toHaveBeenCalled();
  });
});
