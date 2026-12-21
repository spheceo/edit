// @vitest-environment happy-dom
import { afterEach, beforeEach, expect, it, vi } from "vitest";

const invoke = vi.fn();
vi.mock("./appIcon", () => ({}));
vi.mock("./store", () => ({ sendEvent: vi.fn() }));

beforeEach(() => {
  vi.resetModules();
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
  vi.spyOn(navigator, "platform", "get").mockReturnValue("MacIntel");
});

afterEach(() => {
  history.replaceState(null, "", "/");
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  vi.clearAllMocks();
});

const notice = { key: "agent:edit1", title: "Edit ready", body: "Rough cut", path: "/p/edit1" };
const notify = () => window.dispatchEvent(new CustomEvent("edit:notice", { detail: { how: "system", notice } }));

it("posts a headless computer's completion on the Mac viewing it, keeping the machine on the link", async () => {
  history.replaceState(null, "", "/p/other?machine=mini-12345");
  const { attention, watchNotices, sendTest } = await import("./notices");
  const { nativeAvailable, releaseLocalPreview } = await import("./nativePreview");
  releaseLocalPreview();
  expect(invoke).toHaveBeenCalledWith("preview_close", undefined);
  expect(nativeAvailable()).toBe(false);
  expect(attention()).toMatchObject({ app: false, system: true, path: "/p/other" });
  const stop = watchNotices();
  try {
    notify();
    expect(invoke).toHaveBeenCalledWith("notices_post", { notice: { ...notice, path: "/p/edit1?machine=mini-12345" } });
    await sendTest();
    expect(invoke).toHaveBeenCalledWith("notices_test", { path: "/p/other?machine=mini-12345" });
  } finally {
    stop();
  }
});

it("keeps local playback and notifications native and follows a click back to the owning computer", async () => {
  const devices = await import("./devices");
  const switchMachine = vi.spyOn(devices, "switchMachine").mockImplementation(() => {});
  const { attention, watchNotices } = await import("./notices");
  const { nativeAvailable, releaseLocalPreview } = await import("./nativePreview");
  releaseLocalPreview();
  expect(nativeAvailable()).toBe(true);
  expect(attention()).toMatchObject({ app: true, system: false });
  const stop = watchNotices();
  try {
    notify();
    expect(invoke).not.toHaveBeenCalled();
    const path = "/p/edit1?machine=mini-12345";
    window.dispatchEvent(new CustomEvent("edit:open", { detail: path }));
    expect(switchMachine).toHaveBeenCalledWith("mini-12345", path);
  } finally {
    stop();
  }
});
