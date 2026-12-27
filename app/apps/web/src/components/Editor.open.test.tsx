// @vitest-environment happy-dom
// Opening an edit: one that's here shows at once, read-only until the cloud says who has it; one that isn't is
// brought here first.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

import type { CloudStatus } from "../lib/cloud";

const server = vi.hoisted(() => ({ here: true, project: null as unknown, saved: [] as unknown[], answer: null as null | ((status: unknown) => void), refuse: null as null | ((error: unknown) => void) }));
vi.mock("../lib/playback", () => ({
  preview: { onStatus: () => () => {}, sections: null, speed: 1, seek: () => {}, hint: () => {}, toggle: () => {}, pause: () => {}, play: () => {}, setSpeed: () => {} },
  playhead: { frame: 0, playing: false, subscribe: () => () => {} },
}));
vi.mock("../lib/api", async (original) => {
  const real = await original<typeof import("../lib/api")>();
  return {
    ...real,
    request: async () => ({ export: null }),
    api: {
      ...real.api,
      project: async () => {
        if (!server.here) throw new real.ApiError("no such project", 404, {});
        return { rev: 1, project: server.project };
      },
      saveChanges: async (_id: string, rev: number, patch: unknown) => {
        server.saved.push(patch);
        return { rev: rev + 1 };
      },
      resetAsked: async () => ({ pending: null }),
      mediaStatus: async () => ({ media: {} }),
      footageReady: () => new Promise(() => {}),
    },
  };
});
vi.mock("../lib/cloud", async (original) => ({
  ...(await original<typeof import("../lib/cloud")>()),
  cloudApi: {
    open: () =>
      new Promise((resolve, reject) => {
        server.answer = resolve;
        server.refuse = reject;
      }),
    close: async () => {},
  },
}));
vi.mock("../lib/store", async (original) => ({ ...(await original<typeof import("../lib/store")>()), connectEvents: () => {}, settled: async () => {}, leave: async () => {}, syncScriptJob: async () => {} }));
vi.mock("../lib/notes", async (original) => ({ ...(await original<typeof import("../lib/notes")>()), followNotes: () => {} }));
vi.mock("../lib/effects", async (original) => ({ ...(await original<typeof import("../lib/effects")>()), loadEffects: async () => {} }));
vi.mock("./Viewer", () => ({ Viewer: () => <div data-viewer />, toggleFullscreen: () => {} }));
vi.mock("./TopBar", () => ({ TopBar: () => null }));
vi.mock("./AgentPanel", () => ({ AgentPanel: () => null }));
vi.mock("./ChatDock", () => ({ ChatDock: () => null }));
vi.mock("./MissingBanner", () => ({ ImportProblems: () => null }));
vi.mock("../lib/footageBack", () => ({ useFootageBack: () => {} }));
vi.mock("./FileBrowser", () => ({ FileBrowser: () => null }));
vi.mock("./ShareDialog", () => ({ ShareDialog: () => null }));

import { ApiError } from "../lib/api";
import { useEditor } from "../lib/store";
import { media, projectOf, track, video } from "../lib/timelineFixture";
import { Editor } from "./Editor";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const project = { ...projectOf({ tracks: [track("v1", "video")], media: [media("m")], clips: [video("a", "v1", 0, 100, "m")] }), channel: "c" };
const mine: CloudStatus = { cloud: true, on: true, lock: "held", writable: true, sync: "synced" };
let root: Root | null = null;
const page = () => document.body.textContent ?? "";
const shown = () => document.querySelector("[data-viewer]") !== null;
const settle = () => act(async () => void (await new Promise((resolve) => setTimeout(resolve, 0))));
const rename = (name: string) => act(async () => useEditor.getState().edit((draft) => void (draft.name = name)));

beforeEach(async () => {
  Object.assign(server, { here: true, project, saved: [], answer: null, refuse: null });
  useEditor.getState().close();
  const holder = document.createElement("div");
  document.body.replaceChildren(holder);
  root = createRoot(holder);
  await act(async () => root!.render(<Editor id={project.id} />));
  await settle();
});
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
});

it("shows an edit that's here before the cloud says who has it, and edits it once it does", async () => {
  expect(shown()).toBe(true);
  expect(page()).not.toContain("is editing");
  await rename("Too soon");
  expect(useEditor.getState().project?.name).toBe(project.name);
  await act(async () => server.answer!(mine));
  await rename("Mine");
  expect(useEditor.getState().project?.name).toBe("Mine");
});

it("stays read-only when a teammate has it", async () => {
  await act(async () => server.answer!({ ...mine, lock: "elsewhere", writable: false, holder: "Kim" }));
  expect(page()).toContain("Kim is editing");
  await rename("Not mine");
  expect(useEditor.getState().project?.name).toBe(project.name);
});

it("takes an edit that isn't this account's away", async () => {
  await act(async () => server.refuse!(new ApiError("This account doesn't have this kind of video.", 403, {})));
  expect(shown()).toBe(false);
  expect(page()).toContain("This account doesn't have this kind of video.");
});

it("waits for one that's only in the cloud", async () => {
  await act(async () => root?.unmount());
  server.here = false;
  const holder = document.createElement("div");
  document.body.replaceChildren(holder);
  root = createRoot(holder);
  useEditor.getState().close();
  await act(async () => root!.render(<Editor id={project.id} />));
  await settle();
  expect(shown()).toBe(false);
  server.here = true;
  await act(async () => server.answer!(mine));
  await settle();
  expect(shown()).toBe(true);
});
