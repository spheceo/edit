// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { Devices, useWhere } from "./Devices";
import { firstComputer, OLDEST, tooOld, type Device, type Machine } from "../lib/devices";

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
  localStorage.clear();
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

  it("opens on the first online computer by itself, or the one last picked here", async () => {
    history.replaceState(null, "", "/");
    await show([{ ...mini, online: false }, laptop]);
    expect(calls.switchMachine).toHaveBeenCalledWith(laptop.machine, "/", true);
    calls.switchMachine.mockClear();
    act(() => root.unmount());
    root = createRoot(node);
    localStorage.setItem("edit.web.computer", mini.machine);
    await show([laptop, mini]);
    expect(calls.switchMachine).toHaveBeenCalledWith(mini.machine, "/", true);
  });

  it("leaves Home's offline computer for one that's on, and says so when none is", async () => {
    calls.selected = mini.machine;
    history.replaceState(null, "", "/?machine=" + mini.machine);
    await show([{ ...mini, online: false }, { ...laptop, online: false }]);
    expect(calls.switchMachine).not.toHaveBeenCalled();
    expect(node.querySelector("h1")).not.toBeNull();
    calls.directory.mockResolvedValue({ devices: [{ ...mini, online: false }, laptop], local: null });
    await act(async () => { window.dispatchEvent(new Event("online")); });
    expect(calls.switchMachine).toHaveBeenCalledWith(laptop.machine, expect.stringMatching(/^\//), true);
  });

  it("shows the list when it's asked for", async () => {
    calls.selected = "";
    history.replaceState(null, "", "/?machine=");
    await show([mini, laptop]);
    expect(node.textContent).toContain("Choose a computer");
    expect(calls.switchMachine).not.toHaveBeenCalled();
  });

  it("opens a project on its own computer while that's on, else on this one", async () => {
    calls.selected = mini.machine;
    let where!: ReturnType<typeof useWhere>;
    const Read = () => { where = useWhere(); return null; };
    calls.directory.mockResolvedValue({ devices: [mini, laptop, { ...mini, machine: "asleep-123", name: "Studio", online: false }], local: null });
    await act(async () => root.render(<Devices><Read /></Devices>));
    expect(where.several).toBe(true);
    expect(where.of(null)).toMatchObject({ name: "Mini", here: true });
    expect(where.of("Studio")).toMatchObject({ name: "Studio", here: false });
    act(() => where.open(where.of("Laptop"), "/p/one"));
    expect(calls.switchMachine).toHaveBeenCalledWith(laptop.machine, "/p/one");
    calls.switchMachine.mockClear();
    act(() => where.open(where.of("Studio"), "/p/two"));
    act(() => where.open(where.of("A teammate's Mac"), "/p/two"));
    expect(calls.switchMachine).not.toHaveBeenCalled();
    expect(location.pathname).toBe("/p/two");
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

  it("asks for an update where Edit is too old for this page, opens once it's done, and picks another by itself", async () => {
    const old = { ...mini, build: `nightly-${OLDEST - 1}` };
    calls.selected = mini.machine;
    await show([old, laptop]);
    expect(node.querySelector("h1")!.textContent).toBe("Update Edit on Mini");
    expect(node.textContent).not.toContain("Workspace");
    calls.directory.mockResolvedValue({ devices: [{ ...mini, build: `nightly-${OLDEST}` }, laptop], local: null });
    await act(async () => { window.dispatchEvent(new Event("online")); });
    expect(node.textContent).toBe("Workspace");
    expect(firstComputer({ devices: [old, laptop], local: null })).toBe(laptop.machine);
    expect(firstComputer({ devices: [old], local: null })).toBe(mini.machine);
    for (const build of [null, "v0.0.1", `nightly-${OLDEST + 40}`]) expect(tooOld({ build })).toBe(false);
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
