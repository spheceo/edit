// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
// happy-dom's Web Animations reject when cancelled; motion animates by itself without them.
delete (Element.prototype as { animate?: unknown }).animate;

const mocks = vi.hoisted(() => ({
  scriptRows: vi.fn(),
  importScript: vi.fn(),
  createProject: vi.fn(),
  attachScript: vi.fn(),
  upload: vi.fn(),
  deleteProject: vi.fn(),
  firstPrompt: vi.fn(),
  scriptPreview: vi.fn(),
  navigate: vi.fn(),
  switchMachine: vi.fn(),
  project: vi.fn(),
  directory: vi.fn(),
  toast: vi.fn(),
  checkVideos: vi.fn(),
  unlinkedCases: vi.fn(),
  importYoutube: vi.fn(),
  importDrive: vi.fn(),
  importCompilation: vi.fn(),
  trelloCard: vi.fn(),
  rememberTrelloChannel: vi.fn(async (_place: unknown) => ({ ok: true })),
}));

vi.mock("../lib/api", async () => {
  const actual = await vi.importActual<typeof import("../lib/api")>("../lib/api");
  return {
    ...actual,
    api: {
      ...actual.api,
      scriptRows: (...args: unknown[]) => mocks.scriptRows(...args),
      importScript: (...args: unknown[]) => mocks.importScript(...args),
      createProject: (...args: unknown[]) => mocks.createProject(...args),
      attachScript: (...args: unknown[]) => mocks.attachScript(...args),
      project: (...args: unknown[]) => mocks.project(...args),
      deleteProject: (...args: unknown[]) => mocks.deleteProject(...args),
      firstPrompt: (...args: unknown[]) => mocks.firstPrompt(...args),
      scriptPreview: (...args: unknown[]) => mocks.scriptPreview(...args),
    },
  };
});

vi.mock("../script/api", () => ({
  checkVideos: (...args: unknown[]) => mocks.checkVideos(...args),
  unlinkedCases: (...args: unknown[]) => mocks.unlinkedCases(...args),
  importYoutube: (...args: unknown[]) => mocks.importYoutube(...args),
  importDrive: (...args: unknown[]) => mocks.importDrive(...args),
  importCompilation: (...args: unknown[]) => mocks.importCompilation(...args),
  trelloCard: (...args: unknown[]) => mocks.trelloCard(...args),
  rememberTrelloChannel: (place: { channel: string }) => mocks.rememberTrelloChannel(place),
}));

vi.mock("../lib/devices", async (original) => ({
  ...(await original<typeof import("../lib/devices")>()),
  directory: mocks.directory,
  switchMachine: mocks.switchMachine,
}));

vi.mock("../lib/route", () => ({
  navigate: (...args: unknown[]) => mocks.navigate(...args),
  usePath: () => "/",
}));

vi.mock("../lib/upload", () => ({
  projectUploader: (project: string, options: { chat: boolean; machine: string | null }) => (file: File) => mocks.upload(project, options, file),
}));

vi.mock("../lib/account", () => ({
  useAccount: (select: (state: unknown) => unknown) => select({ account: { person: { sub: "person" }, admin: true, perms: [] } }),
  makesVideos: () => true,
  writesScripts: () => true,
}));

vi.mock("../script/can", () => ({
  CAN: {},
  useGrants: () => ({
    singleKinds: ["foia", "interrogation", "courtroom"],
    compilationKinds: ["foia", "interrogation", "courtroom"],
    has: () => true,
  }),
}));

const channel = { key: "ch-test", title: "Test Channel", avatar: null, compilation: true, lanes: {}, addons: {} } as unknown as Channel;

import { useChannels, type Channel } from "../lib/channels";
vi.mock("../lib/channels", async (original) => ({
  ...(await original<typeof import("../lib/channels")>()),
  loadChannels: vi.fn(async () => {}),
}));

import { ApiError } from "../lib/api";
import { useEditor } from "../lib/store";
import { NewProject } from "./NewProject";
import { ContextMenuHost } from "./ContextMenu";
import { Devices } from "./Devices";

let root: Root | null = null;
let container: HTMLDivElement | null = null;

function setInputValue(node: HTMLInputElement | HTMLTextAreaElement, value: string) {
  const proto = node instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
  const setter = Object.getOwnPropertyDescriptor(proto, "value")!.set!;
  setter.call(node, value);
  node.dispatchEvent(new Event("input", { bubbles: true }));
}

function findButton(label: string | RegExp): HTMLButtonElement {
  const buttons = Array.from(document.querySelectorAll("button"));
  const found = buttons.find((button) => {
    const text = (button.textContent ?? "").trim();
    return typeof label === "string" ? text === label : label.test(text);
  });
  if (!found) throw new Error(`Button not found: ${String(label)}. Have: ${buttons.map((b) => JSON.stringify(b.textContent?.trim())).join(", ")}`);
  return found;
}

const field = (label: string) => document.querySelector<HTMLInputElement | HTMLTextAreaElement>(`[aria-label="${label}"]`)!;

async function flush() {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });
}

async function renderDialog(props: { work: "edit" | "script"; open?: boolean; onClose?: () => void }) {
  if (container === null) {
    container = document.createElement("div");
    document.body.append(container);
    root = createRoot(container);
  }
  await act(async () => {
    root!.render(<NewProject work={props.work} open={props.open ?? true} onClose={props.onClose ?? vi.fn()} />);
  });
  await flush();
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.clearAllMocks();
  useChannels.setState({ channels: [channel] });
  useEditor.setState({ toast: mocks.toast } as never);
  mocks.scriptRows.mockResolvedValue({
    scripts: [
      {
        id: "script-1",
        title: "Officer Stops Suspect",
        rev: 1,
        updatedAt: Date.now(),
        updatedBy: null,
        createdBy: null,
        project: null,
        handoff: null,
        clips: 8,
        durationMs: 600_000,
        built: true,
        style: "bodycam",
      },
    ],
  });
  mocks.importScript.mockResolvedValue({ project: "proj-from-script" });
  mocks.createProject.mockResolvedValue({ project: { id: "proj-doc" } });
  mocks.attachScript.mockResolvedValue({ ok: true });
  mocks.project.mockResolvedValue({ project: { id: "proj-doc" } });
  mocks.deleteProject.mockResolvedValue({ ok: true });
  mocks.firstPrompt.mockResolvedValue({ ok: true });
  mocks.scriptPreview.mockResolvedValue({ title: "Doc Title", style: "bodycam", files: 2, narration: 10, seconds: 600 });
  mocks.importYoutube.mockResolvedValue({ id: "yt-1" });
  mocks.importDrive.mockResolvedValue({ id: "dr-1" });
  mocks.importCompilation.mockResolvedValue({ id: "comp-1" });
});

afterEach(() => {
  act(() => root?.unmount());
  root = null;
  container?.remove();
  container = null;
  document.body.innerHTML = "";
  vi.useRealTimers();
});

describe("NewProject auto-start after import", () => {
  const mini = "mini-12345";

  async function renderOnLaptop() {
    mocks.directory.mockResolvedValue({
      local: "laptop-123",
      devices: [
        { machine: "laptop-123", name: "Laptop", online: true },
        { machine: mini, name: "Studio", online: true },
        { machine: "asleep-123", name: "Other", online: false },
      ],
    });
    container = document.createElement("div");
    document.body.append(container);
    root = createRoot(container);
    await act(async () => {
      root!.render(<Devices><NewProject work="edit" open onClose={vi.fn()} /><ContextMenuHost /></Devices>);
    });
  }

  it("keeps the typed title while changing computers and waiting for both Doc previews", async () => {
    mocks.scriptRows.mockResolvedValue({ scripts: [] });
    type Answer = (preview: { title: string }) => void;
    let original!: Answer;
    let remote!: Answer;
    mocks.scriptPreview
      .mockReturnValueOnce(new Promise<{ title: string }>((resolve) => { original = resolve; }))
      .mockReturnValueOnce(new Promise<{ title: string }>((resolve) => { remote = resolve; }));
    await renderOnLaptop();
    const url = "https://docs.google.com/document/d/abc123/edit";
    await act(async () => setInputValue(field("Script"), url));
    await act(async () => { vi.advanceTimersByTime(350); });
    expect(mocks.scriptPreview).toHaveBeenCalledWith(url, null);
    await act(async () => findButton(/Laptop/).click());
    await act(async () => findButton(/Studio/).click());
    await act(async () => { vi.advanceTimersByTime(350); });
    expect(mocks.scriptPreview).toHaveBeenLastCalledWith(url, mini);
    const title = field("Title");
    await act(async () => setInputValue(title, "My title"));
    await act(async () => original({ title: "Old title" }));
    expect(findButton("Start the edit").disabled).toBe(true);
    await act(async () => remote({ title: "Suggested title" }));
    expect(title.value).toBe("My title");
    expect(findButton("Start the edit").disabled).toBe(false);
  });

  it("the chosen computer owns the script, its import and the first message even on retry", async () => {
    await renderOnLaptop();
    await act(async () => findButton(/Laptop/).click());
    expect(findButton(/Other/).disabled).toBe(true);
    await act(async () => findButton(/Studio/).click());
    expect(mocks.scriptRows).toHaveBeenLastCalledWith(mini);
    await act(async () => findButton(/Officer Stops Suspect/).click());
    mocks.firstPrompt.mockRejectedValueOnce(new Error("Try again shortly"));
    await act(async () => findButton("Start the edit").click());
    expect(mocks.importScript).toHaveBeenCalledWith("script-1", { channel: "ch-test" }, mini);
    expect(mocks.switchMachine).not.toHaveBeenCalled();
    expect(document.querySelector<HTMLButtonElement>('[aria-label="Run on Studio"]')?.disabled).toBe(true);
    await act(async () => findButton("Try again").click());
    expect(mocks.importScript).toHaveBeenCalledTimes(1);
    expect(mocks.firstPrompt).toHaveBeenCalledTimes(2);
    expect(mocks.firstPrompt).toHaveBeenLastCalledWith("proj-from-script", "Start the editing workflow.", mini);
    expect(mocks.switchMachine).toHaveBeenCalledWith(mini, "/p/proj-from-script");
    expect(mocks.navigate).not.toHaveBeenCalled();
  });

  it.each([
    ["the import never started", { project: { id: "proj-doc" } }, 2],
    ["the import had started and only its answer was lost", { project: { id: "proj-doc", script: { blocks: [] } } }, 1],
  ])("a dropped connection keeps the project and its recording for the next try (%s)", async (_, found, attached) => {
    mocks.scriptRows.mockResolvedValue({ scripts: [] });
    mocks.upload.mockResolvedValue({ media: "recording" });
    await renderOnLaptop();
    await act(async () => findButton(/Laptop/).click());
    await act(async () => findButton(/Studio/).click());
    const url = "https://docs.google.com/document/d/abc123/edit";
    await act(async () => {
      setInputValue(field("Script"), url);
      const data = new DataTransfer();
      data.items.add(new File(["voice"], "narrator.wav"));
      document.querySelector("[data-script]")!.dispatchEvent(Object.assign(new Event("drop", { bubbles: true }), { dataTransfer: data }));
    });
    await act(async () => { vi.advanceTimersByTime(350); });
    // The tunnel drops as the import is asked for, and is still down on the first look after it.
    mocks.attachScript.mockRejectedValueOnce(new ApiError("The tunnel isn’t answering.", 502, null));
    mocks.project.mockRejectedValueOnce(new ApiError("The tunnel isn’t answering.", 502, null)).mockResolvedValue(found);
    await act(async () => findButton("Start the edit").click());
    await act(async () => findButton("Try again").click());
    expect(mocks.attachScript).toHaveBeenCalledTimes(1);
    await act(async () => findButton("Try again").click());
    expect(mocks.project).toHaveBeenLastCalledWith("proj-doc", mini);
    expect(mocks.createProject).toHaveBeenCalledTimes(1);
    expect(mocks.upload).toHaveBeenCalledTimes(1);
    expect(mocks.deleteProject).not.toHaveBeenCalled();
    expect(mocks.attachScript).toHaveBeenCalledTimes(attached);
    expect(mocks.attachScript).toHaveBeenLastCalledWith("proj-doc", url, undefined, mini);
    expect(mocks.firstPrompt).toHaveBeenCalledWith("proj-doc", "Start the editing workflow.", mini);
  });

  it("queues firstPrompt by default when starting an edit from a script, and skips it when turned off", async () => {
    const onClose = vi.fn();
    await renderDialog({ work: "edit", onClose });

    await act(async () => {
      findButton(/Officer Stops Suspect/).click();
    });
    expect(findButton("Start the edit").disabled).toBe(false);

    // Auto-start turned OFF; clicking it must NOT submit the form.
    const toggle = findButton("Auto-start");
    expect(toggle.getAttribute("aria-checked")).toBe("true");
    expect(field("First message")).not.toBeNull();

    await act(async () => {
      toggle.click();
    });
    expect(mocks.importScript).not.toHaveBeenCalled();
    expect(toggle.getAttribute("aria-checked")).toBe("false");
    expect(field("First message")).toBeNull();
    expect(findButton("Import footage").disabled).toBe(false);

    // Submitting imports the script without queuing firstPrompt.
    await act(async () => {
      findButton("Import footage").click();
    });
    await flush();

    expect(mocks.importScript).toHaveBeenCalledWith("script-1", { channel: "ch-test" }, null);
    expect(mocks.firstPrompt).not.toHaveBeenCalled();
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(mocks.navigate).toHaveBeenCalledWith("/p/proj-from-script");

    // Reopening resets auto-start back to ON and queues firstPrompt again.
    await renderDialog({ work: "edit", open: false, onClose });
    await renderDialog({ work: "edit", open: true, onClose });
    await act(async () => {
      findButton(/Officer Stops Suspect/).click();
    });
    await act(async () => {
      findButton("Start the edit").click();
    });
    await flush();

    expect(mocks.firstPrompt).toHaveBeenCalledWith("proj-from-script", "Start the editing workflow.", null);
  });

  it("respects the choice for edits from a pasted Google Doc and hides the toggle for blank edits", async () => {
    const onClose = vi.fn();
    mocks.scriptRows.mockResolvedValue({ scripts: [] });
    await renderDialog({ work: "edit", onClose });

    // Blank edit: nothing to import, so nothing to start after it.
    expect(() => findButton("Auto-start")).toThrow("Button not found");
    expect(findButton("Create empty edit").disabled).toBe(true);

    // Paste a Google Doc link: switch appears and defaults ON.
    await act(async () => {
      setInputValue(field("Script"), "https://docs.google.com/document/d/abc123/edit");
    });
    await act(async () => {
      vi.advanceTimersByTime(350);
    });
    await flush();

    const toggle = findButton("Auto-start");
    expect(toggle.getAttribute("aria-checked")).toBe("true");

    // Turn OFF and submit: creates project + attaches script, skips firstPrompt.
    await act(async () => {
      toggle.click();
    });
    await act(async () => {
      findButton("Import footage").click();
    });
    await flush();

    expect(mocks.createProject).toHaveBeenCalledTimes(1);
    expect(mocks.attachScript).toHaveBeenCalledWith("proj-doc", "https://docs.google.com/document/d/abc123/edit", undefined, null);
    expect(mocks.firstPrompt).not.toHaveBeenCalled();
    expect(mocks.toast).toHaveBeenCalledWith("“Doc Title”: importing its footage", "info");
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it.each([false, true])("starts the Doc import after its recording upload settles (fails: %s)", async (fails) => {
    mocks.scriptRows.mockResolvedValue({ scripts: [] });
    let finishUpload!: () => void;
    mocks.upload.mockReturnValueOnce(new Promise((resolve, reject) => {
      finishUpload = () => {
        if (fails) reject(new Error("connection lost"));
        else resolve({ media: "recording" });
      };
    }));
    await renderDialog({ work: "edit" });

    const url = "https://docs.google.com/document/d/abc123/edit";
    const file = new File(["voice"], "narrator.wav");
    const drop = () => {
      const data = new DataTransfer();
      data.items.add(file);
      document.querySelector("[data-script]")!.dispatchEvent(Object.assign(new Event("drop", { bubbles: true }), { dataTransfer: data }));
    };
    await act(async () => {
      setInputValue(field("Script"), url);
      drop();
    });
    expect(document.body.textContent).toContain("narrator.wav");
    await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Remove narrator.wav"]')!.click());
    expect(document.body.textContent).not.toContain("narrator.wav");
    await act(async () => {
      drop();
      vi.advanceTimersByTime(350);
    });
    expect(document.body.textContent).toContain("narrator.wav");
    await act(async () => findButton("Start the edit").click());
    expect(mocks.upload).toHaveBeenCalledWith("proj-doc", { chat: false, machine: null }, file);
    expect(mocks.createProject.mock.invocationCallOrder[0]!).toBeLessThan(mocks.upload.mock.invocationCallOrder[0]!);
    expect(mocks.attachScript).not.toHaveBeenCalled();

    await act(async () => finishUpload());
    expect(mocks.attachScript).toHaveBeenCalledWith("proj-doc", url, fails ? "narrator.wav: connection lost" : undefined, null);
  });

  it("omits build for YouTube, Drive, and compilation scripts when Auto-start is off", async () => {
    // 1. Single YouTube video, opted out
    mocks.checkVideos.mockResolvedValue([{ url: "https://youtu.be/abc123", title: "Suspect Chase", durationMs: 600_000, reuse: false, problem: null, warning: null }]);
    const onClose = vi.fn();
    await renderDialog({ work: "script", onClose });

    const textarea = field("Footage");
    await act(async () => {
      setInputValue(textarea, "https://youtu.be/abc123");
    });
    await act(async () => {
      vi.advanceTimersByTime(550);
    });
    await flush();

    await act(async () => {
      findButton("Auto-start").click();
    });
    await act(async () => {
      findButton("Import footage").click();
    });
    await flush();

    expect(mocks.importYoutube).toHaveBeenCalledWith("https://youtu.be/abc123", undefined, "Suspect Chase", undefined, undefined, "ch-test", null);
    expect(mocks.toast).toHaveBeenCalledWith("“Suspect Chase”: importing its footage", "info");

    // 2. Single Drive folder, default ON -> passes "" so server builds after import
    mocks.checkVideos.mockResolvedValue([{ url: "https://drive.google.com/drive/folders/folder1", title: "Bodycam Folder", durationMs: 900_000, reuse: false, problem: null, warning: null }]);
    await renderDialog({ work: "script", open: false, onClose });
    await renderDialog({ work: "script", open: true, onClose });
    await act(async () => {
      setInputValue(field("Footage"), "https://drive.google.com/drive/folders/folder1");
    });
    await act(async () => {
      vi.advanceTimersByTime(550);
    });
    await flush();
    await act(async () => {
      findButton("Write the script").click();
    });
    await flush();

    expect(mocks.importDrive).toHaveBeenCalledWith("https://drive.google.com/drive/folders/folder1", undefined, "Bodycam Folder", undefined, "", "ch-test", null);
    expect(mocks.toast).toHaveBeenCalledWith("“Bodycam Folder”: importing its footage, then writing the script", "info");

    // 3. Compilation, opted out -> passes undefined for build
    mocks.checkVideos.mockImplementation(async ([line]: [string]) => [
      { url: line, title: line.endsWith("1") ? "Case One" : "Case Two", durationMs: 300_000, reuse: false, problem: null, warning: null },
    ]);
    await renderDialog({ work: "script", open: false, onClose });
    await renderDialog({ work: "script", open: true, onClose });
    await act(async () => {
      setInputValue(field("Footage"), "https://youtu.be/vid1\nhttps://youtu.be/vid2");
    });
    await act(async () => {
      vi.advanceTimersByTime(550);
    });
    await flush();
    await act(async () => {
      findButton("Auto-start").click();
    });
    await act(async () => {
      findButton("Import footage").click();
    });
    await flush();

    expect(mocks.importCompilation).toHaveBeenCalledWith("Case One", ["https://youtu.be/vid1", "https://youtu.be/vid2"], false, undefined, undefined, "ch-test", null, []);
  });

  it("asks for the channel first when there are several, and goes on with one press", async () => {
    useChannels.setState({ channels: [channel, { ...channel, key: "ch-other", title: "Other Channel" } as Channel] });
    await renderDialog({ work: "edit" });
    expect(field("Title")).toBeNull();
    await act(async () => findButton(/Other Channel/).click());
    await act(async () => findButton(/Officer Stops Suspect/).click());
    expect((field("Title") as HTMLInputElement).value).toBe("Officer Stops Suspect");
    await act(async () => findButton("Start the edit").click());
    expect(mocks.importScript).toHaveBeenCalledWith("script-1", { channel: "ch-other" }, null);
  });

  it("offers the channel's latest four scripts, never a list to scroll, and finds the rest by name, with the edit one has", async () => {
    const row = (n: number, more = {}) => ({ id: `s-${n}`, title: `Case ${n}`, updatedAt: n, updatedBy: null, createdBy: null, project: null, handoff: null, clips: 1, durationMs: 60_000, built: true, style: null, channel: "ch-test", ...more });
    mocks.scriptRows.mockResolvedValue({ scripts: [...[1, 2, 3, 4, 5, 6].map((n) => row(n)), row(7, { project: "p-7" }), row(8, { channel: "ch-other" }), row(9, { built: false })] });
    await renderDialog({ work: "edit" });
    const offered = () => Array.from(document.querySelectorAll("button")).map((one) => /^Case \d/.exec(one.textContent ?? "")?.[0]).filter(Boolean);
    expect(offered()).toEqual(["Case 6", "Case 5", "Case 4", "Case 3"]);
    await act(async () => setInputValue(field("Script"), "case 7"));
    expect(offered()).toEqual(["Case 7"]);
    await act(async () => findButton(/^Case 7/).click());
    await act(async () => findButton("Open its edit").click());
    expect(mocks.navigate).toHaveBeenCalledWith("/p/p-7");
    expect(mocks.importScript).not.toHaveBeenCalled();
  });

  // Dec 17: a teammate on one channel read its unpicked tile as a label, and Start the edit stayed off.
  it("starts on the only channel, so a pasted Doc is ready to edit without picking it", async () => {
    mocks.scriptRows.mockResolvedValue({ scripts: [] });
    await renderDialog({ work: "edit" });
    expect(document.querySelector("[data-option]")).toBeNull();
    expect(document.querySelector("h2")!.parentElement!.textContent).toContain("Test Channel");
    await act(async () => {
      setInputValue(field("Script"), "https://docs.google.com/document/d/abc123/edit");
    });
    await act(async () => {
      vi.advanceTimersByTime(350);
    });
    await flush();
    expect(findButton("Start the edit").disabled).toBe(false);
  });

  it("sends the cases a paste names without a link, so the script knows they're missing", async () => {
    mocks.unlinkedCases.mockResolvedValue(["Case 4: The diner"]);
    mocks.trelloCard.mockResolvedValue({ name: "Cops Thought No One Was Watching", lines: ["https://youtu.be/vid1", "https://youtu.be/vid2"], unlinked: ["Case 3: The park"], channel: "ch-test" });
    mocks.checkVideos.mockImplementation((lines: string[]) => Promise.resolve(lines.map((url) => ({ url, title: url.slice(-4), durationMs: 600_000, reuse: false, problem: null, warning: null }))));
    await renderDialog({ work: "script" });
    await act(async () => {
      setInputValue(document.querySelector("textarea")!, "https://trello.com/c/e2ILZPKP/12-cops\nCase 4: The diner");
    });
    await act(async () => {
      vi.advanceTimersByTime(550);
    });
    await flush();
    await flush();
    await act(async () => {
      findButton("Write the script").click();
    });
    await flush();
    expect(mocks.importCompilation.mock.calls.at(-1)?.at(-1)).toEqual(["Case 3: The park", "Case 4: The diner"]);
  });

  it.each([
    ["one linked case beside one that isn't is a compilation missing it", "Case 1: The arrest\nhttps://youtu.be/vid1\nCase 2: The park", ["Case 2: The park"]],
    ["a heading over its link isn't missing it", "Case 1: The arrest\nhttps://youtu.be/vid1\nCase 2: The park\nhttps://youtu.be/vid2", []],
    ["one video under its heading is its own case", "Case 1: The arrest\nhttps://youtu.be/vid1", null],
  ])("%s", async (_, paste, unlinked) => {
    mocks.unlinkedCases.mockResolvedValue(unlinked ?? []);
    mocks.checkVideos.mockImplementation((lines: string[]) => Promise.resolve(lines.map((url) => ({ url, title: url.slice(-4), durationMs: 600_000, reuse: false, problem: null, warning: null }))));
    mocks.importCompilation.mockClear();
    mocks.importYoutube.mockClear();
    await renderDialog({ work: "script" });
    await act(async () => {
      setInputValue(document.querySelector("textarea")!, paste);
      setInputValue(document.querySelector<HTMLInputElement>("input[type=text], input:not([type])")!, "Cops");
    });
    await act(async () => {
      vi.advanceTimersByTime(550);
    });
    await flush();
    await flush();
    await act(async () => {
      [...document.querySelectorAll("button")].find((one) => one.textContent?.includes(channel.title))?.click();
    });
    await act(async () => {
      findButton("Write the script").click();
    });
    await flush();
    expect(mocks.unlinkedCases).toHaveBeenLastCalledWith(paste.split("\n"), null);
    expect(mocks.importCompilation.mock.calls.at(-1)?.at(-1) ?? null).toEqual(unlinked);
    expect(mocks.importYoutube).toHaveBeenCalledTimes(unlinked === null ? 1 : 0);
  });

  it("picks a pasted Trello card's channel when none is picked yet (#104)", async () => {
    useChannels.setState({ channels: [channel, { ...channel, key: "ch-other", title: "Other Channel" } as Channel] });
    mocks.trelloCard.mockResolvedValue({ name: "Teacher Lies to Detectives", lines: ["https://youtu.be/abc123"], channel: "ch-test" });
    mocks.checkVideos.mockResolvedValue([{ url: "https://youtu.be/abc123", title: "Teacher Interview", durationMs: 600_000, reuse: false, problem: null, warning: null }]);
    await renderDialog({ work: "script" });
    // Pasted over the channels, before any is picked.
    const paste = Object.assign(new Event("paste", { cancelable: true }), { clipboardData: { getData: (type: string) => (type === "text/plain" ? "https://trello.com/c/e2ILZPKP/12-teacher" : "") } });
    await act(async () => void window.dispatchEvent(paste));
    expect(document.body.textContent).toContain("Footage pasted");
    await act(async () => {
      vi.advanceTimersByTime(550);
    });
    await flush();
    await flush();
    await act(async () => {
      findButton("Write the script").click();
    });
    await flush();
    expect(mocks.importYoutube).toHaveBeenCalledWith("https://youtu.be/abc123", undefined, "Teacher Lies to Detectives", undefined, "", "ch-test", null);
  });
});
