// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ComputerRows, Devices, useWhere } from "./Devices";
import { chooseChannel, useBuilds } from "../lib/builds";
import { thisMachine } from "../lib/platform";
import { navigate } from "../lib/route";
import type { UpdateStatus } from "../lib/update";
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
  useAccount: (pick: (state: unknown) => unknown) => pick({ account: { person: { sub: "person", email: "person@example.com" } } }),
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

  it("comes back to the computer last worked on, not one it only fell back to", async () => {
    calls.selected = laptop.machine;
    history.replaceState(null, "", "/?machine=" + laptop.machine);
    localStorage.setItem("edit.web.computer", mini.machine);
    await show([mini, laptop]);
    expect(localStorage.getItem("edit.web.computer")).toBe(mini.machine);
    await act(async () => navigate("/p/edit"));
    expect(localStorage.getItem("edit.web.computer")).toBe(laptop.machine);
  });

  it("opens a desktop on the computer last used from it while that's on, else on itself", async () => {
    calls.web = false;
    history.replaceState(null, "", "/");
    localStorage.setItem("edit.web.computer", laptop.machine);
    await show([mini, laptop], mini.machine);
    expect(calls.switchMachine).toHaveBeenCalledWith(laptop.machine, "/", true);
    expect(node.textContent).not.toContain("Workspace");
    calls.switchMachine.mockClear();
    act(() => root.unmount());
    root = createRoot(node);
    await show([mini, { ...laptop, online: false }], mini.machine);
    expect(node.textContent).toContain("Workspace");
    expect(calls.switchMachine).not.toHaveBeenCalled();
    // It coming on later never takes the page away.
    calls.directory.mockResolvedValue({ devices: [mini, laptop], local: mini.machine });
    await act(async () => { window.dispatchEvent(new Event("online")); });
    expect(calls.switchMachine).not.toHaveBeenCalled();
    // Looking at the other's Home as it goes offline: back to its own.
    act(() => root.unmount());
    root = createRoot(node);
    calls.selected = laptop.machine;
    await show([mini, { ...laptop, online: false }], mini.machine);
    expect(calls.switchMachine).toHaveBeenCalledWith(null, "/", true);
    // Work on its own makes it the last used.
    act(() => root.unmount());
    root = createRoot(node);
    calls.selected = null;
    history.replaceState(null, "", "/p/edit");
    await show([mini, laptop], mini.machine);
    expect(localStorage.getItem("edit.web.computer")).toBeNull();
  });

  it("lists the person's work with every computer offline, with nothing to open or start", async () => {
    const work = [
      { id: "1", kind: "edit", name: "Mine", by: { sub: "person", name: "Me" }, on: "Mini", at: Date.now() },
      { id: "2", kind: "script", name: "A teammate's", by: { sub: "other", name: "Other" }, on: "Studio", at: Date.now() },
    ];
    vi.stubGlobal("fetch", vi.fn(async () => Response.json({ work })));
    history.replaceState(null, "", "/");
    await show([{ ...mini, online: false }, { ...laptop, online: false }]);
    expect(node.querySelector("h1")!.textContent).toBe("Your computers are offline");
    expect([...node.querySelectorAll("li")].map((one) => one.textContent?.trim())).toEqual(["MineMinijust now"]);
    expect(node.querySelector("li button, li a")).toBeNull();
    expect([...node.querySelectorAll("button")].map((one) => one.textContent)).toEqual(["Refresh", "Manage", "Sign out"]);
    expect(calls.switchMachine).not.toHaveBeenCalled();
    calls.directory.mockResolvedValue({ devices: [{ ...mini, online: false }, laptop], local: null });
    await act(async () => { window.dispatchEvent(new Event("online")); });
    expect(calls.switchMachine).toHaveBeenCalledWith(laptop.machine, "/", true);
    vi.unstubAllGlobals();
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
    const old = { ...mini, build: `nightly-${OLDEST.nightly - 1}` };
    calls.selected = mini.machine;
    await show([old, laptop]);
    expect(node.querySelector("h1")!.textContent).toBe("Update Edit on Mini");
    expect(node.textContent).not.toContain("Workspace");
    calls.directory.mockResolvedValue({ devices: [{ ...mini, build: `nightly-${OLDEST.nightly}` }, laptop], local: null });
    await act(async () => { window.dispatchEvent(new Event("online")); });
    expect(node.textContent).toBe("Workspace");
    expect(firstComputer({ devices: [old, laptop], local: null })).toBe(laptop.machine);
    expect(firstComputer({ devices: [old], local: null })).toBe(mini.machine);
    for (const build of [null, "v0.0.1", `nightly-${OLDEST.nightly + 40}`]) expect(tooOld({ build })).toBe(false);
    // Once there are releases, one before the oldest that works is asked too; run from source never is.
    const oldest = { nightly: 160, release: "0.0.10" };
    for (const build of ["nightly-159", "v0.0.9"]) expect(tooOld({ build }, oldest), build).toBe(true);
    for (const build of ["nightly-160", "v0.0.10", "v0.1.0", "v0.0.0", null]) expect(tooOld({ build }, oldest), String(build)).toBe(false);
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

describe("the computers in Settings", () => {
  const at = (current: string, latest: string | null, more: Partial<UpdateStatus> = {}): UpdateStatus => ({ current, latest, channel: "nightly", stable: null, phase: "idle", progress: 0, error: null, enabled: true, ...more });
  const on: Record<string, UpdateStatus | null> = {};
  const asked: string[] = [];
  const button = (name: string) => [...node.querySelectorAll<HTMLButtonElement>("button")].find((one) => (one.getAttribute("aria-label") ?? one.textContent) === name);
  const rows = () => [...node.querySelectorAll("li")].map((one) => one.textContent);
  const wait = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });

  beforeEach(() => {
    vi.useFakeTimers();
    asked.length = 0;
    useBuilds.setState({}, true);
    calls.selected = mini.machine;
    vi.stubGlobal("fetch", vi.fn(async (path: string, init: RequestInit = {}) => {
      const [, machine, rest] = /^\/api\/devices\/([^/]+)\/api\/update(.*)$/u.exec(path)!;
      const status = on[machine!];
      if (!status) throw new TypeError("Starting again");
      if (init.method === "PUT") Object.assign(status, JSON.parse(init.body as string), { latest: status.stable });
      if (init.method === "POST") Object.assign(status, { phase: "downloading", progress: 0.4 });
      if (init.method !== "GET") asked.push(init.method + rest + " " + machine);
      return Response.json(status);
    }));
  });
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });
  const open = async () => {
    calls.directory.mockResolvedValue({ devices: [mini, laptop, { ...mini, machine: "asleep-123", name: "Studio", build: "nightly-150", online: false }], local: null });
    await act(async () => root.render(<Devices><ComputerRows channel /></Devices>));
    // The answers take a few turns to land on a busy computer; no time passes meanwhile.
    for (let turn = 0; turn < 10; turn += 1) await wait(0);
  };

  it("says each one's build and updates them all from here, to the end", async () => {
    on[mini.machine] = at("nightly-152", "nightly-153");
    on[laptop.machine] = at("nightly-151", "nightly-153");
    await open();
    expect(rows().slice(0, 3)).toEqual(["MiniNightly 152 → Nightly 153Update", "LaptopNightly 151 → Nightly 153Update", "StudioOffline · Nightly 150Remove"]);
    await act(async () => button("Update all")!.click());
    expect(asked).toEqual(["POST mini-12345", "POST laptop-123"]);
    expect(rows()[0]).toBe("MiniNightly 152Updating… 40%");
    // One is held by its agent; the other goes quiet and comes back on the new build.
    on[mini.machine] = at("nightly-152", "nightly-153", { phase: "restarting" });
    on[laptop.machine] = null;
    await wait(9_000);
    expect(rows()[0]).toContain("Updates when its agent is done");
    expect(rows()[1]).toContain("Updating…");
    on[laptop.machine] = at("nightly-153", null);
    await wait(1_500);
    expect(rows()[1]).toBe("LaptopNightly 153");
    // One that never comes back is said, not left updating for good.
    on[mini.machine] = null;
    await wait(130_000);
    expect(rows()[0]).toContain("Didn’t come back after updating");
  });

  it("offers Stable once there's a release, and picking it puts it on every computer", async () => {
    on[mini.machine] = at("nightly-153", null);
    on[laptop.machine] = at("nightly-153", null);
    await open();
    expect(rows().at(-1)).toBe("Nightly");
    for (const machine of [mini.machine, laptop.machine]) on[machine] = at("nightly-153", null, { stable: "v0.0.1" });
    await wait(60_000);
    await act(async () => { await chooseChannel([mini.machine, laptop.machine], "stable"); });
    expect(asked).toEqual(["PUT/channel mini-12345", "PUT/channel laptop-123", "POST mini-12345", "POST laptop-123"]);
    expect(rows().at(-1)).toBe("Stable");
  });

  it("calls the computer it works on by what it is", async () => {
    calls.directory.mockResolvedValue({ devices: [{ ...mini, model: "Macmini9,1" }], local: null });
    await act(async () => root.render(<Devices>Workspace</Devices>));
    expect(thisMachine()).toBe("your Mac");
    calls.directory.mockResolvedValue({ devices: [{ ...mini, model: "XPS 15 9530" }], local: null });
    await act(async () => { window.dispatchEvent(new Event("online")); });
    expect(thisMachine()).toBe("your PC");
  });
});
