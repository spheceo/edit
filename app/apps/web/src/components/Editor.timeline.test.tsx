// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const opened = vi.hoisted(() => ({ project: null as unknown }));
// GET /api/projects/{id}/export (store.ts `syncExport`): the project's export as the server has it.
const exportNow = vi.hoisted(() => ({ state: null as unknown, asked: [] as string[] }));
vi.mock("../lib/playback", () => {
  const preview = { onStatus: () => () => {}, sections: null, speed: 1, seek: () => {}, hint: () => {}, toggle: () => {}, pause: () => {}, play: () => {}, setSpeed: () => {} };
  const playhead = { frame: 0, playing: false, subscribe: () => () => {} };
  return { preview, playhead };
});
vi.mock("../lib/api", async (original) => {
  const real = await original<typeof import("../lib/api")>();
  return {
    ...real,
    request: async (method: string, path: string) => {
      exportNow.asked.push(`${method} ${path}`);
      return { export: exportNow.state };
    },
    api: {
      ...real.api,
      project: async () => ({ rev: 1, project: opened.project }),
      resetAsked: async () => ({ pending: null }),
      mediaStatus: async () => ({ media: {} }),
    },
  };
});
vi.mock("../lib/cloud", async (original) => ({ ...(await original<typeof import("../lib/cloud")>()), cloudApi: { open: async () => null, close: async () => {} } }));
vi.mock("../lib/store", async (original) => ({ ...(await original<typeof import("../lib/store")>()), connectEvents: () => {}, settled: async () => {}, leave: async () => {}, syncScriptJob: async () => {} }));
vi.mock("../lib/notes", async (original) => ({ ...(await original<typeof import("../lib/notes")>()), followNotes: () => {} }));
vi.mock("../lib/effects", async (original) => ({ ...(await original<typeof import("../lib/effects")>()), loadEffects: async () => {} }));
vi.mock("./Viewer", () => ({ Viewer: () => <div data-viewer />, toggleFullscreen: () => {} }));
vi.mock("./TopBar", () => ({ TopBar: () => null }));
vi.mock("./AgentPanel", () => ({ AgentPanel: () => null }));
vi.mock("./ChatDock", () => ({ ChatDock: () => null }));
vi.mock("./CloudBanner", () => ({ CloudBanner: () => null }));
vi.mock("./MissingBanner", () => ({ ImportProblems: () => null }));
vi.mock("../lib/footageBack", () => ({ useFootageBack: () => {} }));
vi.mock("./FileBrowser", () => ({ FileBrowser: () => null }));
vi.mock("./ShareDialog", () => ({ ShareDialog: () => null }));
vi.mock("./FootageReady", () => ({ useFootage: () => ({ phase: "ready", card: null, answer: null, openNow: () => {} }), FootageDialog: () => null }));

import { discardFiles, useChatFiles } from "../lib/chatFiles";
import { useEditor } from "../lib/store";
import { hooks as loaderHooks, timelineMedia } from "../lib/timelineMedia";
import { audio, media, projectOf, text, track, video } from "../lib/timelineFixture";
import { toggleTimeline, useTimelineShown } from "../lib/timelineShown";
import type { Project } from "../lib/types";
import { Editor } from "./Editor";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const noContext = new Proxy({ measureText: (words: string) => ({ width: words.length * 6 }) }, { get: (own, key) => (key in own ? own[key as keyof typeof own] : () => {}), set: () => true });

let root: Root | null = null;
const realLoader = { ...loaderHooks };
const fetched: string[] = [];
beforeEach(() => {
  localStorage.clear();
  useTimelineShown.setState({ open: false });
  fetched.length = 0;
  loaderHooks.fetch = async (url: string) => {
    fetched.push(url);
    return new Response("not here", { status: 404 });
  };
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockImplementation(() => noContext as never);
  for (const [name, value] of [["clientWidth", 1000], ["clientHeight", 300]] as const) Object.defineProperty(HTMLElement.prototype, name, { configurable: true, get: () => value });
  globalThis.ResizeObserver = class {
    constructor(private callback: ResizeObserverCallback) {}
    observe() {
      this.callback([], this as unknown as ResizeObserver);
    }
    unobserve() {}
    disconnect() {}
  } as unknown as typeof ResizeObserver;
  globalThis.requestAnimationFrame = (step: FrameRequestCallback) => {
    step(0);
    return 0;
  };
});
afterEach(() => {
  act(() => root?.unmount());
  root = null;
  document.body.innerHTML = "";
  vi.restoreAllMocks();
  Object.assign(loaderHooks, realLoader);
  timelineMedia.clear();
});

function edit(): Project {
  return projectOf({
    tracks: [track("v1", "video"), track("subs", "video", true), track("a1", "audio")],
    media: [media("f1")],
    clips: [video("c1", "v1", 0, 900, "f1"), audio("c2", "a1", 0, 900, "f1"), text("c3", "subs", 0, 60, "Hello")],
  });
}

async function open(project: Project) {
  opened.project = project;
  const container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  await act(async () => root!.render(<Editor id={project.id} />));
  // The project's ask, then its load.
  await act(async () => {
    for (let at = 0; at < 20; at++) await Promise.resolve();
  });
  return container;
}

async function reopen(project: Project) {
  act(() => root?.unmount());
  document.body.innerHTML = "";
  return open(project);
}

const key = (key: string) => act(() => void window.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true })));

describe("the timeline in the editor", () => {
  it("is off until it's turned on: the editor opens, asking the server for no pictures or waveforms", async () => {
    const container = await open(edit());
    expect(container.querySelector("[data-viewer]")).not.toBeNull();
    expect(container.querySelector("[data-timeline]")).toBeNull();
    expect(fetched.filter((url) => url.includes("/frames") || url.includes("/peaks"))).toEqual([]);
  });

  it("turned on (the player's button, or T) it shows and asks for its pictures; it stays on after a reopening; turned off it's gone", async () => {
    let container = await open(edit());
    act(() => toggleTimeline());
    expect(container.querySelector("[data-timeline]")).not.toBeNull();
    expect(fetched.some((url) => url.includes("/media/f1/frames?"))).toBe(true);
    expect(fetched.some((url) => url.includes("/media/f1/peaks"))).toBe(true);
    // Remembered: reopened, and read again from this computer's storage.
    expect(localStorage.getItem("edit.timeline")).toBe("open");
    container = await reopen(edit());
    expect(container.querySelector("[data-timeline]")).not.toBeNull();
    vi.resetModules();
    expect((await import("../lib/timelineShown")).useTimelineShown.getState().open).toBe(true);
    // T, the button's key, turns it off again, and that's remembered too.
    key("t");
    expect(container.querySelector("[data-timeline]")).toBeNull();
    expect(localStorage.getItem("edit.timeline")).toBeNull();
    container = await reopen(edit());
    expect(container.querySelector("[data-timeline]")).toBeNull();
  });

  it("retired editing shortcuts leave the edit untouched", async () => {
    await open(edit());
    act(() => toggleTimeline());
    const before = useEditor.getState().project;
    for (const one of ["s", "Backspace", "Delete", "c", "v", "m", "n", "g"]) key(one);
    act(() => void window.dispatchEvent(new KeyboardEvent("keydown", { key: "d", metaKey: true, bubbles: true })));
    expect(useEditor.getState().project).toBe(before);
    expect(useEditor.getState().rev).toBe(1);
  });

});

// Audit E9 (Nov 21): opening the editor (a reload, or back from another project) reset the export to nothing and only
// a reconnect asked for it again, so a queued, graphics-waiting or failed export vanished, Export was offered, and
// pressing it was refused with "this project already has an export running".
describe("the export's state when the editor opens", () => {
  afterEach(() => {
    exportNow.state = null;
    exportNow.asked.length = 0;
  });

  it("is asked of the server on load and shown", async () => {
    exportNow.state = { state: "queued", progress: 0, path: "/x.mp4", waiting: "rendering the cutfx-21 effect" };
    const project = edit();
    await open(project);
    expect(exportNow.asked).toContain(`GET /api/projects/${project.id}/export`);
    expect(useEditor.getState().exportState).toMatchObject({ state: "queued", waiting: "rendering the cutfx-21 effect" });
  });
});

describe("files dropped anywhere in the editor", () => {
  it("are held with the project's next message, nothing asked of the server", async () => {
    const project = edit();
    await open(project);
    const asked = vi.fn(() => new Promise<Response>(() => {}));
    const uploads = vi.fn();
    vi.stubGlobal("fetch", asked);
    vi.stubGlobal("XMLHttpRequest", uploads);
    const files = [new File(["clip"], "bodycam.mp4", { type: "video/mp4" }), new File(["x"], "case")];
    const items = files.map((file) => ({ kind: "file", webkitGetAsEntry: () => ({ name: file.name, isDirectory: file.name === "case" }) }));
    const drop = Object.assign(new Event("drop", { bubbles: true, cancelable: true }), { dataTransfer: { files, items, types: ["Files"] } });
    await act(async () => void document.body.dispatchEvent(drop));
    expect(drop.defaultPrevented).toBe(true);
    expect(useChatFiles.getState().chats[`project:${project.id}`]).toMatchObject([{ name: "bodycam.mp4", state: "held" }]);
    expect(useEditor.getState().toasts.at(-1)?.text).toBe("case: folders can't be attached");
    expect([asked.mock.calls, uploads.mock.calls]).toEqual([[], []]);
    discardFiles();
    vi.unstubAllGlobals();
  });
});
