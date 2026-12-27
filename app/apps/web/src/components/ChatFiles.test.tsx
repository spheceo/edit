// @vitest-environment happy-dom
// A file attached in any chat (an edit's, a script's, an idea's, a thumbnail's) stays on this device until Send: each
// real screen here, with what it asks of the server watched.
import { act, type ReactElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("../lib/playback", async (original) => ({ ...(await original<typeof import("../lib/playback")>()), playhead: { frame: 12 } }));

import { useAgent } from "../lib/agent";
import { discardFiles, holdingFiles } from "../lib/chatFiles";
import { cancelSent, pendingOf } from "../lib/sentNow";
import { useEditor } from "../lib/store";
import { IdeaScreen } from "../ideas/page";
import { Editor as ScriptEditor } from "../script/editor";
import type { Script } from "../script/types";
import { ThumbnailScreen } from "../thumbnails/page";
import { AgentPanel } from "./AgentPanel";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
// happy-dom's Web Animations reject when cancelled; motion animates by itself without them.
delete (Element.prototype as { animate?: unknown }).animate;

/** An upload, answered by hand. */
class Upload {
  static all: Upload[] = [];
  status = 0;
  responseText = "";
  timeout = 0;
  url = "";
  body: Blob | null = null;
  aborted = false;
  upload: { onprogress?: (event: { loaded: number }) => void; onload?: () => void } = {};
  onload?: () => void;
  onerror?: () => void;
  onabort?: () => void;
  onloadend?: () => void;
  open(_method: string, url: string) {
    this.url = url;
  }
  setRequestHeader() {}
  send(body: Blob) {
    this.body = body;
    Upload.all.push(this);
  }
  abort() {
    this.aborted = true;
    this.onabort?.();
    this.onloadend?.();
  }
  answer(value: unknown, status = 200) {
    this.status = status;
    this.responseText = JSON.stringify(value);
    this.onload?.();
    this.onloadend?.();
  }
}

const SCRIPT = "11111111-2222-3333-4444-555555555555";
const script = {
  id: SCRIPT, title: "A case", sourceKind: "file", sourceUrl: "", originalPath: "", status: "ready", stage: "", progress: 1, error: null, durationMs: 1000,
  words: [{ id: "w1", startMs: 0, endMs: 500, text: "Hello" }], clips: [{ id: "c0", kind: "cut-in", startMs: 0, endMs: 0, narration: "It began." }], overview: [], revision: 1, updatedAt: 1, createdAt: 1,
} as unknown as Script;
const idea = {
  id: "i1", workspace: "bodycam", sources: [], steer: "", wantsSummary: false, niche: null, titles: [{ text: "Chase" }], main: "Chase", thumbnailGuide: "", guideBy: "claude", base: null, images: [], summary: "",
  footage: [], notes: "", status: "ready", skipped: null, duplicate: null, card: null, changes: null, run: null, chat: [], createdAt: 0, createdBy: "", updatedAt: 0,
};
const thumb = { id: "t1", title: "Door", design: { layers: [] }, images: [], chat: [], comments: [], run: null, createdAt: 0, updatedAt: 0 };

interface Surface {
  screen: () => ReactElement;
  file: () => File;
  /** Where its files go up, and what the server says of one. */
  uploads: string;
  landed: unknown;
  /** Where the message goes, and what of it names the file. */
  posts: string;
  carries: unknown;
}
const png = () => new File([new Uint8Array(100)], "still.png", { type: "image/png" });
const mp4 = () => new File([new Uint8Array(100)], "bodycam.mp4", { type: "video/mp4" });
const SURFACES: Record<string, Surface> = {
  "an edit's chat": {
    screen: () => <AgentPanel />, file: mp4, uploads: "/api/projects/p1/upload?", landed: { rev: 1, added: ["m1"], project: null },
    posts: "/api/projects/p1/agent", carries: { text: "Use this", playhead: "12", attachments: JSON.stringify([{ name: "bodycam.mp4", kind: "video", media: "m1" }]), send_id: expect.any(String) },
  },
  "a script's chat": {
    screen: () => <ScriptEditor script={script} onChange={() => {}} onBack={() => {}} />, file: mp4, uploads: `/api/script/scripts/${SCRIPT}/upload?`, landed: { upload: "up1", name: "bodycam.mp4" },
    posts: `/api/script/scripts/${SCRIPT}/revise`, carries: expect.objectContaining({ request: "Use this", files: ["up1"] }),
  },
  "an idea's chat": {
    screen: () => <IdeaScreen id="i1" />, file: png, uploads: "/api/ideas/i1/chat-images?", landed: { image: { id: "im1", key: "edit/ideas/i1/im1.png" } },
    posts: "/api/ideas/i1/chat", carries: { text: "Use this", images: [{ id: "im1", key: "edit/ideas/i1/im1.png" }] },
  },
  "a thumbnail's chat": {
    screen: () => <ThumbnailScreen id="t1" />, file: png, uploads: "/api/thumbnails/t1/images?", landed: { image: { id: "im1" } },
    posts: "/api/thumbnails/t1/chat", carries: { text: "Use this", images: ["im1"] },
  },
};

let root: Root;
let container: HTMLElement;
let refuse: boolean;
type Waiter = { id: string; text: string; files: { name: string; landed: unknown }[]; failure?: string; focus?: unknown };
let waiting: Waiter[];
let changes: { path: string; action: string }[];
let posted: { path: string; body: unknown; at: number; refused: boolean }[];
let asked: string[];
/** What each chat has been sent, as its server keeps it. */
const kept = (path: string) =>
  posted.filter((one) => one.path === path && !one.refused).map(({ body, at }) => ({ role: "producer", kind: "user", id: `kept-${at}`, at, send_id: (body as { send_id?: string }).send_id, text: (body as { text?: string }).text }));
const messages = (surface: Surface) => posted.filter((one) => one.path === surface.posts).map((one) => one.body);

const wait = (ms = 0) => act(async () => void (await new Promise((done) => setTimeout(done, ms))));
const until = (check: () => void) => act(async () => void (await vi.waitFor(check)));

beforeEach(() => {
  localStorage.clear();
  Upload.all = [];
  posted = [];
  waiting = [];
  changes = [];
  asked = [];
  refuse = false;
  const reads = (): Record<string, unknown> => ({
    "/api/agent": { ready: true, provider: "claude" },
    "/api/agent/models": { models: [] },
    "/api/projects/p1/agent": { entries: kept("/api/projects/p1/agent"), running: false, queue: [] },
    "/api/ideas/i1": { idea: { ...idea, chat: kept("/api/ideas/i1/chat") }, rev: 1, place: null, problems: {}, guideProblem: null, style: {} },
    "/api/thumbnails/t1": { thumb: { ...thumb, chat: kept("/api/thumbnails/t1/chat"), updatedAt: posted.length }, rev: 1 },
    [`/api/script/scripts/${SCRIPT}/chat`]: [],
  });
  vi.stubGlobal("XMLHttpRequest", Upload);
  vi.stubGlobal("fetch", async (path: string, init?: RequestInit) => {
    asked.push(path);
    if (path.startsWith("/api/chat-queue/")) {
      if (init?.method === "POST") {
        const { action, id, message } = JSON.parse(String(init.body));
        changes.push({ path, action });
        if (refuse) return Response.json({ error: "Already sent." }, { status: 409 });
        if (action === "cancel") waiting = waiting.filter((row) => row.id !== id);
        if (action === "add") waiting.push(message);
        if (action === "retry") waiting = waiting.map((row) => row.id === id ? { ...row, failure: undefined } : row);
      }
      return Response.json(waiting);
    }
    if (init?.method === "POST" && Object.values(SURFACES).some((one) => one.posts === path)) {
      posted.push({ path, body: JSON.parse(String(init.body)), at: Date.now(), refused: refuse });
      return refuse ? Response.json({ error: "Someone else is editing this." }, { status: 409 }) : Response.json({ ok: true, startedAt: Date.now() });
    }
    // Anything else a screen asks isn't answered.
    return path in reads() ? Response.json(reads()[path]) : new Promise(() => {});
  });
  Object.defineProperty(document, "fonts", { configurable: true, value: Object.assign(new EventTarget(), { add: () => {} }) });
  vi.stubGlobal("FontFace", class { load = async () => this; });
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(new Proxy({ measureText: () => ({ width: 100 }) }, { get: (own, key) => (key in own ? own[key as keyof typeof own] : () => {}), set: () => true }) as never);
  useEditor.setState({ project: { id: "p1", clips: [], media: [], tracks: [], settings: { fps: 30 } } as never, toasts: [] } as never);
  useAgent.setState({ project: null, entries: [], queue: [], running: false, loaded: false, failed: null });
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});
afterEach(() => {
  act(() => root.unmount());
  discardFiles();
  for (const chat of ["p1", `script:${SCRIPT}`, "idea:i1", "thumbnail:t1"]) for (const one of pendingOf(chat)) cancelSent(one.id);
  document.body.replaceChildren();
  Reflect.deleteProperty(document, "fonts");
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const box = () => container.querySelector<HTMLElement>('[role="textbox"]')!;
const attached = () => container.querySelectorAll('[aria-label="Attached files"] [role="listitem"]').length;
const button = (words: string) => [...container.querySelectorAll("button")].find((one) => one.textContent?.trim() === words);

async function open(surface: Surface) {
  await act(async () => root.render(surface.screen()));
  await until(() => expect(box()?.getAttribute("contenteditable")).toBe("plaintext-only"));
  await wait(20);
}
async function attach(...files: File[]) {
  const input = container.querySelector<HTMLInputElement>('form input[type="file"]')!;
  Object.defineProperty(input, "files", { value: files, configurable: true });
  await act(async () => void input.dispatchEvent(new Event("change", { bubbles: true })));
}
async function send(words: string) {
  await act(async () => {
    box().append(words);
    box().dispatchEvent(new Event("input", { bubbles: true }));
  });
  await act(async () => void box().dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })));
}

describe.each(Object.entries(SURFACES))("a file attached in %s", (_name, surface) => {
  it("asks nothing of any server until it's sent, and taken off leaves nothing", async () => {
    await open(surface);
    const before = asked.length;
    await attach(surface.file());
    await wait(30);
    expect(attached()).toBe(1);
    expect([Upload.all.length, asked.slice(before), posted]).toEqual([0, [], []]);
    // The page asks before it's left.
    const leaving = new Event("beforeunload", { cancelable: true });
    window.dispatchEvent(leaving);
    expect(leaving.defaultPrevented).toBe(true);
    await act(async () => container.querySelector<HTMLButtonElement>(`[aria-label="Remove ${surface.file().name}"]`)!.click());
    expect([attached(), holdingFiles()]).toEqual([0, false]);
    await send("No file");
    await until(() => expect(messages(surface)).toHaveLength(1));
    expect(Upload.all).toEqual([]);
    expect(JSON.stringify(messages(surface)[0])).not.toContain(surface.file().name);
  });

  it("goes up on Send, and then the message with it", async () => {
    await open(surface);
    await attach(surface.file());
    await send("Use this");
    // The box is free at once; the message shows, waiting on its file.
    expect([attached(), box().textContent]).toEqual([0, ""]);
    await until(() => expect(Upload.all).toHaveLength(1));
    expect(Upload.all[0]!.url.startsWith(surface.uploads)).toBe(true);
    expect(container.textContent).toContain("Use this");
    expect(posted).toEqual([]);
    // Nobody's working on it yet: nothing to stop.
    expect(container.querySelector('[aria-label="Stop"]')).toBeNull();
    await act(async () => Upload.all[0]!.upload.onprogress!({ loaded: 42 }));
    await wait(1050);
    expect(container.textContent).toContain("Uploading 42%");
    await act(async () => Upload.all[0]!.answer(surface.landed));
    await until(() => expect(messages(surface)).toEqual([surface.carries]));
    expect(holdingFiles()).toBe(false);
  });

  it("sent again after the send failed, isn't uploaded again", async () => {
    refuse = true;
    await open(surface);
    await attach(surface.file());
    await send("Use this");
    await until(() => expect(Upload.all).toHaveLength(1));
    await act(async () => Upload.all[0]!.answer(surface.landed));
    await until(() => expect(messages(surface)).toHaveLength(1));
    await wait(20);
    refuse = false;
    // A script's goes back in the box, as one without a file does; the others keep it on the message.
    if (button("Retry") !== undefined) await act(async () => button("Retry")!.click());
    else {
      expect([attached(), box().textContent]).toEqual([1, "Use this"]);
      await act(async () => void box().dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })));
    }
    await until(() => expect(messages(surface)).toHaveLength(2));
    expect(messages(surface)).toEqual([surface.carries, surface.carries]);
    expect(Upload.all).toHaveLength(1);
  });

  it("cancelled as it goes up, stops there: nothing sent, words and file back in the box", async () => {
    await open(surface);
    await attach(surface.file());
    await send("Use this");
    await until(() => expect(Upload.all).toHaveLength(1));
    await wait(1050);
    await act(async () => button("Cancel")!.click());
    await wait(20);
    expect(Upload.all[0]!.aborted).toBe(true);
    expect([posted, attached(), box().textContent]).toEqual([[], 1, "Use this"]);
    expect(button("Cancel")).toBeUndefined();
  });
});

describe.each([
  ["an idea's chat", "idea/i1"],
  ["a thumbnail's chat", "thumbnail/t1"],
  ["a script's chat", "script/" + SCRIPT],
] as const)("the shared queue in %s", (name, endpoint) => {
  it("shows a saved failure, retries it and lets another upload wait on the server", async () => {
    waiting = [{ id: "first", text: "Earlier", files: [], failure: "Could not send." }];
    const surface = SURFACES[name]!;
    await open(surface);
    await act(async () => button("Retry")!.click());
    await until(() => expect(button("Steer")).toBeDefined());
    await act(async () => button("Steer")!.click());
    const file = surface.file();
    await attach(file);
    await send("One more");
    await until(() => expect(Upload.all).toHaveLength(1));
    await act(async () => Upload.all[0]!.answer(surface.landed));
    await until(() => expect(waiting).toHaveLength(2));
    const { id, text, files, focus } = waiting[1]!;
    expect(id).toMatch(/^[0-9a-f]{24}$/);
    expect(text).toBe("One more");
    expect(files[0]!.name).toBe(file.name);
    expect(files[0]).not.toHaveProperty("file");
    if (endpoint.startsWith("script/")) {
      expect(files[0]!.landed).toMatchObject({ upload: "up1" });
      expect(focus).toMatchObject({ selected: [] });
    }
    const rows = () => container.querySelectorAll('[aria-label="Queued messages"] [role="listitem"]');
    await until(() => expect(rows()).toHaveLength(2));
    await act(async () => rows()[1]!.querySelector<HTMLButtonElement>('[title="Edit"]')!.click());
    await until(() => expect(attached()).toBe(1));
    expect(box().textContent).toContain("One more");
    await act(async () => rows()[0]!.querySelector<HTMLButtonElement>('[title="Remove"]')!.click());
    await until(() => expect(rows()).toHaveLength(0));
    expect(changes).toEqual(["retry","steer","add","cancel","cancel"].map((action) => ({ path: "/api/chat-queue/" + endpoint, action })));
    await send("");
    await until(() => expect(messages(surface)).toHaveLength(1));
    expect(Upload.all).toHaveLength(1);
  });

  it("never restores a duplicate when the server can't cancel a message", async () => {
    waiting = [{ id: "first", text: "Earlier", files: [] }];
    await open(SURFACES[name]!);
    refuse = true;
    await act(async () => container.querySelector<HTMLButtonElement>('[aria-label="Queued messages"] [title="Edit"]')!.click());
    expect(box().textContent).not.toContain("Earlier");
    expect(waiting).toHaveLength(1);
  });
});

describe("a queued request keeps its context", () => {
  it.each([
    "[Quoted from the marked clip: “Narration 1”] Make this shorter",
    "[Quoted from narration 1 (clip c0, characters 0–2): “It”] Make this shorter",
  ])("returns the original clip when editing %s", async (text) => {
    const surface = SURFACES["a script's chat"]!;
    waiting = [{ id: "first", text, files: [], focus: { selected: ["c0"], pointed: true } }];
    await open(surface);
    await act(async () => container.querySelector<HTMLButtonElement>('[aria-label="Queued messages"] [title="Edit"]')!.click());
    await until(() => expect(box().textContent).toContain("Make this shorter"));
    await send(" please");
    await until(() => expect(messages(surface)).toHaveLength(1));
    expect(messages(surface)[0]).toMatchObject({ focus: { selected: ["c0"], pointed: true } });
    if (text.includes("characters")) expect(messages(surface)[0]).toMatchObject({ request: expect.stringContaining("clip c0, characters 0–2") });
  });

  it("drops only the removed narration when editing a queued request with other marked clips", async () => {
    const surface = SURFACES["a script's chat"]!;
    const text = "[Quoted from the marked clip: “0:05–0:12”] Cut this, keep [Quoted from narration 1 (clip c0, characters 0–2): “It”]";
    waiting = [{ id: "mixed", text, files: [], focus: { selected: ["c1", "c0"], marked: { "0:05–0:12": ["c1"] }, pointed: true } }];
    await open(surface);
    await act(async () => container.querySelector<HTMLButtonElement>('[aria-label="Queued messages"] [title="Edit"]')!.click());
    await until(() => expect(box().querySelectorAll("[data-quote-id]")).toHaveLength(2));
    await act(async () => box().querySelectorAll<HTMLButtonElement>('[aria-label="Remove the quote"]')[1]!.click());
    await send(" the rest");
    await until(() => expect(messages(surface)).toHaveLength(1));
    expect(messages(surface)[0]).toMatchObject({ focus: { selected: ["c1"], pointed: true } });
  });

  it("shows the result of a late upload to a reopened chat even when the first read was empty", async () => {
    const surface = SURFACES["an idea's chat"]!;
    waiting = [{ id: "first", text: "Earlier", files: [] }];
    await open(surface);
    await attach(surface.file());
    await send("After the upload");
    await until(() => expect(Upload.all).toHaveLength(1));
    await act(async () => root.render(null));
    waiting = [];
    await open(surface);
    await act(async () => Upload.all[0]!.answer(surface.landed));
    await until(() => expect(waiting).toHaveLength(1));
    await until(() => expect(container.querySelector('[aria-label="Queued messages"]')?.textContent).toContain("After the upload"));
  });

  it("never hides an accepted queue entry behind an older reconnect response", async () => {
    const surface = SURFACES["an idea's chat"]!;
    waiting = [{ id: "first", text: "Earlier", files: [] }];
    await open(surface);
    const fetch = globalThis.fetch;
    let release!: () => void;
    const blocked = new Promise<void>((done) => { release = done; });
    vi.stubGlobal("fetch", async (path: string, init?: RequestInit) => {
      if (path.startsWith("/api/chat-queue/") && init?.method === "POST") await blocked;
      return fetch(path, init);
    });
    await send("After reconnect");
    await act(async () => window.dispatchEvent(new Event("edit:connected")));
    await act(async () => release());
    await until(() => expect(waiting).toHaveLength(2));
    await until(() => expect(container.querySelector('[aria-label="Queued messages"]')?.textContent).toContain("After reconnect"));
  });
});

describe("a message queued behind a turn", () => {
  it("in an edit's chat puts its file up before it joins the server's queue, and × there stops it", async () => {
    const surface = SURFACES["an edit's chat"]!;
    await open(surface);
    await act(async () => useAgent.setState({ running: true }));
    await attach(surface.file());
    await send("Use this");
    await until(() => expect(Upload.all).toHaveLength(1));
    expect(container.querySelector('[aria-label="Queued messages"]')!.textContent).toContain("Use this");
    expect(posted).toEqual([]);
    await act(async () => container.querySelector<HTMLButtonElement>('[aria-label="Remove the queued message"]')!.click());
    await wait(20);
    expect([Upload.all[0]!.aborted, posted, attached(), holdingFiles()]).toEqual([true, [], 0, false]);
  });

  it("in an idea's chat waits here, its file too, and × leaves nothing sent", async () => {
    const surface = SURFACES["an idea's chat"]!;
    await open(surface);
    await attach(surface.file());
    await send("Use this");
    await until(() => expect(Upload.all).toHaveLength(1));
    await attach(new File([new Uint8Array(50)], "second.png", { type: "image/png" }));
    await send("Then this");
    expect(container.querySelector('[aria-label="Queued messages"]')!.textContent).toContain("Then this");
    await act(async () => container.querySelector<HTMLButtonElement>('[aria-label="Remove the queued message"]')!.click());
    await act(async () => Upload.all[0]!.answer(surface.landed));
    await until(() => expect(messages(surface)).toEqual([surface.carries]));
    expect([Upload.all.length, holdingFiles()]).toEqual([1, false]);
  });
});

it("the edit a message was sent in gets its file and the message, whatever is open once it's up", async () => {
  const surface = SURFACES["an edit's chat"]!;
  await open(surface);
  await attach(surface.file());
  await send("Use this");
  await until(() => expect(Upload.all).toHaveLength(1));
  await act(async () => {
    useEditor.setState({ project: { id: "p2", clips: [], media: [], tracks: [], settings: { fps: 30 } } as never });
    useAgent.setState({ project: "p2", entries: [], running: false });
  });
  await act(async () => Upload.all[0]!.answer(surface.landed));
  await until(() => expect(messages(surface)).toEqual([surface.carries]));
  expect(useAgent.getState().running).toBe(false);
});

it("pictures dropped or pasted anywhere on a thumbnail's page are held with its next message", async () => {
  await open(SURFACES["a thumbnail's chat"]!);
  const before = asked.length;
  const given = (...files: File[]) => ({ files, items: files.map(() => ({ kind: "file", webkitGetAsEntry: () => null })), types: ["Files"] });
  const paste = Object.assign(new Event("paste", { bubbles: true, cancelable: true }), { clipboardData: given(png()) });
  await act(async () => void document.body.dispatchEvent(paste));
  const drop = Object.assign(new Event("drop", { bubbles: true, cancelable: true }), { dataTransfer: given(new File([new Uint8Array(7)], "door.jpg", { type: "image/jpeg" }), mp4()) });
  await act(async () => void container.querySelector("main")!.dispatchEvent(drop));
  await wait(20);
  expect([paste.defaultPrevented, drop.defaultPrevented, attached()]).toEqual([true, true, 2]);
  expect([Upload.all.length, asked.slice(before)]).toEqual([0, []]);
  expect(JSON.stringify(useEditor.getState())).toContain("bodycam.mp4: Add a JPEG, PNG or WebP picture.");
  await send("Use this");
  await until(() => expect(Upload.all).toHaveLength(2));
});
