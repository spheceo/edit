// @vitest-environment happy-dom
// New edit on a channel: what it offers comes from the channel's add-ons (Sphe, Nov 21: "when you create a project
// in this channel because of the add-on it literally changes the ui and allows you two paths, short form or long
// form"). Short form can be turned on only where the channel's `short-form` says "both" (the server's
// channels.ts `withMade` gives the row its `forms`); a channel making Shorts alone, or nothing set, shows nothing. The
// page sends the form picked and never a frame: the server sets it.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
// happy-dom's Web Animations reject when cancelled; motion animates by itself without them.
delete (Element.prototype as { animate?: unknown }).animate;

const mocks = vi.hoisted(() => ({
  scriptRows: vi.fn(),
  createProject: vi.fn(),
  importScript: vi.fn(),
  firstPrompt: vi.fn(),
  navigate: vi.fn(),
  toast: vi.fn(),
}));

vi.mock("../lib/api", async () => {
  const actual = await vi.importActual<typeof import("../lib/api")>("../lib/api");
  return {
    ...actual,
    api: {
      ...actual.api,
      scriptRows: (...args: unknown[]) => mocks.scriptRows(...args),
      createProject: (...args: unknown[]) => mocks.createProject(...args),
      importScript: (...args: unknown[]) => mocks.importScript(...args),
      firstPrompt: (...args: unknown[]) => mocks.firstPrompt(...args),
    },
  };
});

vi.mock("../lib/route", () => ({ navigate: (...args: unknown[]) => mocks.navigate(...args) }));

// Edit V2 on: every edit is made for a channel.
vi.mock("../lib/account", () => ({
  useAccount: (select: (state: { account: null }) => unknown) => select({ account: null }),
  makesVideos: () => true,
  writesScripts: () => true,
}));

vi.mock("../script/can", () => ({
  CAN: {},
  useGrants: () => ({ singleKinds: ["foia", "interrogation", "courtroom"], compilationKinds: ["foia", "interrogation", "courtroom"], has: () => true }),
}));

const channel = (key: string, title: string, forms?: ("long" | "short")[]) => ({
  key, title, youtubeId: `UC${key.padEnd(22, "x")}`, handle: key, description: "", avatar: null, banner: null, uploads: null, subscribers: 1, videos: 1, views: 1, country: null, publishedAt: null, fetchedAt: 0,
  narration: { kind: "voice", id: "v1", name: "Andrew" }, compilation: false, lanes: { ideas: "", thumbnails: "", script: "", edit: "" }, archived: false, addedBy: null, at: 0,
  ...(forms === undefined ? {} : { forms }),
});
const CHANNELS = vi.hoisted(() => ({ list: [] as unknown[] }));

vi.mock("../lib/channels", async () => ({
  ...(await vi.importActual<typeof import("../lib/channels")>("../lib/channels")),
  loadChannels: vi.fn(async () => {}),
  useChannels: (select: (state: { channels: unknown[]; groups: []; failed: null; teacher: false }) => unknown) => select({ channels: CHANNELS.list, groups: [], failed: null, teacher: false }),
}));

import { useEditor } from "../lib/store";
import { NewProject } from "./NewProject";

let root: Root | null = null;
let container: HTMLDivElement | null = null;

function findButton(label: string | RegExp): HTMLButtonElement {
  const buttons = Array.from(document.querySelectorAll("button"));
  const found = buttons.find((button) => {
    const text = (button.textContent ?? "").trim();
    return typeof label === "string" ? text === label : label.test(text);
  });
  if (!found) throw new Error(`Button not found: ${String(label)}. Have: ${buttons.map((b) => JSON.stringify(b.textContent?.trim())).join(", ")}`);
  return found;
}
const has = (label: string) => Array.from(document.querySelectorAll("button")).some((button) => (button.textContent ?? "").trim() === label);

async function flush() {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });
}

/** New edit opened on `key`, titled. */
async function newEdit(key: string) {
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  await act(async () => {
    root!.render(<NewProject work="edit" open onClose={vi.fn()} start={{ title: "Suspect Chase", text: "", style: "bodycam", channel: key }} />);
  });
  await flush();
}

const create = async () => {
  await act(async () => {
    findButton("Create empty edit").click();
  });
  await flush();
};

beforeEach(() => {
  vi.clearAllMocks();
  CHANNELS.list = [channel("ch-ted", "Inspector Ted"), channel("ch-shorts", "Shorts Placeholder", ["short"]), channel("ch-both", "Snax Dirt", ["long", "short"])];
  useEditor.setState({ toast: mocks.toast } as never);
  mocks.scriptRows.mockResolvedValue({ scripts: [] });
  mocks.createProject.mockResolvedValue({ rev: 1, project: { id: "p-new" } });
  mocks.importScript.mockResolvedValue({ project: "p-from-script" });
  mocks.firstPrompt.mockResolvedValue({});
});

afterEach(() => {
  act(() => root?.unmount());
  root = null;
  container?.remove();
  container = null;
  document.body.innerHTML = "";
});

describe("New edit on a channel: long form or short form", () => {
  it("a channel with nothing set shows no choice, and sends no frame and no form", async () => {
    await newEdit("ch-ted");
    expect(has("Short form")).toBe(false);
    await create();
    expect(mocks.createProject).toHaveBeenCalledWith({ name: "Suspect Chase", channel: "ch-ted" }, null);
  });

  it("a channel making Shorts alone shows no choice either: the server makes the Short", async () => {
    await newEdit("ch-shorts");
    expect(has("Short form")).toBe(false);
    await create();
    expect(mocks.createProject).toHaveBeenCalledWith({ name: "Suspect Chase", channel: "ch-shorts" }, null);
  });

  it('a channel set to "both" offers Short form, off, and sends the one picked', async () => {
    await newEdit("ch-both");
    expect(findButton("Short form").getAttribute("aria-checked")).toBe("false");
    await create();
    expect(mocks.createProject).toHaveBeenLastCalledWith({ name: "Suspect Chase", channel: "ch-both", form: "long" }, null);
    act(() => root?.unmount());
    document.body.innerHTML = "";
    await newEdit("ch-both");
    await act(async () => {
      findButton("Short form").click();
    });
    expect(findButton("Short form").getAttribute("aria-checked")).toBe("true");
    await create();
    expect(mocks.createProject).toHaveBeenLastCalledWith({ name: "Suspect Chase", channel: "ch-both", form: "short" }, null);
  });

  it("goes when another channel is picked, and the choice starts over at long form", async () => {
    await newEdit("ch-both");
    await act(async () => {
      findButton("Short form").click();
    });
    await act(async () => {
      findButton(/Snax Dirt/).click();
    });
    await act(async () => {
      findButton(/Inspector Ted/).click();
    });
    expect(has("Short form")).toBe(false);
    await act(async () => {
      findButton(/Inspector Ted/).click();
    });
    await act(async () => {
      findButton(/Snax Dirt/).click();
    });
    expect(findButton("Short form").getAttribute("aria-checked")).toBe("false");
  });

  it("an edit from a script on that channel sends the form too", async () => {
    mocks.scriptRows.mockResolvedValue({ scripts: [{ id: "s-1", title: "The Chase", built: true, channel: "ch-both", project: null, style: null, compilation: false, durationMs: 60_000, updatedAt: 1, createdBy: null, handoff: null }] });
    await newEdit("ch-both");
    await flush();
    await act(async () => {
      findButton(/The Chase/).click();
    });
    await act(async () => {
      findButton("Short form").click();
    });
    await act(async () => {
      findButton("Start the edit").click();
    });
    await flush();
    expect(mocks.importScript).toHaveBeenCalledWith("s-1", { channel: "ch-both", form: "short" }, null);
  });
});
