// @vitest-environment happy-dom
import { act, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { addQuote, inlineQuote, takeQuotes, type ChatQuote } from "../lib/chatQuotes";
import { restoreQueued } from "../lib/sentNow";
import * as devices from "../lib/devices";
import { escapeCloses } from "../lib/dialog";
import { ChatComposer, SentFiles, type SendResult } from "./ChatComposer";

// happy-dom's Web Animations reject when cancelled; motion animates by itself without them.
delete (Element.prototype as { animate?: unknown }).animate;

const CHAT = "test-chat";
let root: Root;
let sent: { message: string; quotes: ChatQuote[] }[];
let saved: string[];
/** What the chat's send answers (false: it didn't go). */
let answer: SendResult;

/** A chat controlled by its parent. */
function Controlled({ initial, revising }: { initial: string; revising?: boolean }) {
  const [value, setValue] = useState(initial);
  return (
    <ChatComposer
      chat={CHAT}
      running={false}
      revising={revising}
      disabled={false}
      placeholder="Ask"
      value={value}
      onValueChange={(next) => {
        saved.push(next);
        setValue(next);
      }}
      onSend={(message, _files, quotes) => {
        sent.push({ message, quotes });
        return answer;
      }}
      onStop={() => {}}
    />
  );
}

function mount(initial = "", revising?: boolean) {
  const container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  act(() => root.render(<Controlled initial={initial} revising={revising} />));
  return container.querySelector<HTMLElement>('[role="textbox"]')!;
}

/** Typing, as the browser leaves it: the box changed, then `input`. */
function type(box: HTMLElement, change: () => void) {
  act(() => {
    change();
    box.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

const enter = (box: HTMLElement, keyCode = 13) => {
  const event = new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true });
  Object.defineProperty(event, "keyCode", { value: keyCode });
  act(() => void box.dispatchEvent(event));
};

describe("the chat's composer", () => {
  it("never takes clicks that carry on from a send as Stop, however long they go on (Jan 1)", () => {
    vi.useFakeTimers();
    const stop = vi.fn();
    const container = document.createElement("div");
    document.body.append(container);
    root = createRoot(container);
    act(() => root.render(<ChatComposer chat={CHAT} running disabled={false} placeholder="Ask" onSend={() => true} onStop={stop} />));
    const button = container.querySelector<HTMLButtonElement>('button[aria-label="Stop"]')!;
    const after = (ms: number) => act(() => void vi.advanceTimersByTime(ms));
    for (let click = 0; click < 10; click++) {
      after(400);
      act(() => button.click());
    }
    expect(stop).not.toHaveBeenCalled();
    expect(button.getAttribute("aria-disabled")).toBe("true");
    // Left alone a moment, it's Stop.
    after(1500);
    expect(button.getAttribute("aria-disabled")).toBe("false");
    act(() => button.click());
    expect(stop).toHaveBeenCalledTimes(1);
    vi.useRealTimers();
  });

  it("closes the model menu before its parent and leaves outside clicks alone", () => {
    vi.spyOn(globalThis, "fetch").mockImplementation(() => new Promise(() => {}));
    mount("", true);
    const button = document.querySelector<HTMLButtonElement>('button[aria-haspopup="menu"]')!;
    const parent = vi.fn();
    const leave = escapeCloses(parent);
    const escape = () => act(() => void window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", cancelable: true })));
    try {
      act(() => button.click());
      expect(button.getAttribute("aria-expanded")).toBe("true");
      escape();
      expect(button.getAttribute("aria-expanded")).toBe("false");
      expect(parent).not.toHaveBeenCalled();
      act(() => button.click());
      const click = new PointerEvent("pointerdown", { bubbles: true, cancelable: true });
      act(() => void document.body.dispatchEvent(click));
      expect(click.defaultPrevented).toBe(false);
      expect(button.getAttribute("aria-expanded")).toBe("false");
      escape();
      expect(parent).toHaveBeenCalledTimes(1);
    } finally {
      leave();
    }
  });

  beforeEach(() => {
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    sent = [];
    saved = [];
    answer = undefined;
    takeQuotes(CHAT);
  });
  afterEach(() => {
    act(() => root.unmount());
    document.body.replaceChildren();
    vi.restoreAllMocks();
  });

  it("uses the selected computer for the image, its viewer and its open-in-tab link", () => {
    const node = document.createElement("div");
    root = createRoot(node);
    const path = devices.machinePath;
    vi.spyOn(devices, "machinePath").mockImplementation((url) => path(url, "mini-12345"));
    const file = { name: "Still", kind: "image" as const, url: "/api/projects/p/media/m/proxy" };
    act(() => root.render(<SentFiles files={[file]} />));
    const src = "/api/devices/mini-12345" + file.url;
    expect(node.querySelector("a")?.getAttribute("href")).toBe(src);
    expect(node.querySelector("a")?.dataset.viewImage).toBe(src);
    expect(node.querySelector("img")?.getAttribute("src")).toBe(src);
  });

  it("gives a chat that keeps its own words the words alone, the chip staying where it was put", () => {
    const box = mount();
    type(box, () => box.append("make the "));
    act(() => addQuote(CHAT, { from: "narration 3", text: "he ran for the door" }));
    type(box, () => box.append("calmer"));
    expect(saved.at(-1)).toBe("make the  calmer");
    expect(saved.some((one) => one.includes("⁣"))).toBe(false);
    // The chat's own copy of the words coming back didn't rewrite the box.
    expect(box.querySelectorAll("[data-quote-id]")).toHaveLength(1);
    expect(box.firstChild?.textContent).toBe("make the ");
    enter(box);
    expect(sent[0]!.message).toBe(`make the ${inlineQuote({ from: "narration 3", text: "he ran for the door" })} calmer`);
  });

  it("brings back a draft saved with a chip's mark (Nov 12's dev builds) without the stray number", () => {
    const box = mount("make the ⁣3⁣ calmer");
    expect(box.textContent).toBe("make the  calmer");
  });

  it("sends a chip an undo brought back, and drops one with no quote behind it", () => {
    const box = mount();
    act(() => addQuote(CHAT, { from: "title 2", text: "Cops Surprise Husband" }));
    const chip = box.querySelector<HTMLElement>("[data-quote-id]")!;
    type(box, () => chip.remove());
    // Gone with its quote: nothing to send.
    expect(box.closest("form")!.querySelector<HTMLButtonElement>('button[type="submit"]')!.disabled).toBe(true);
    type(box, () => box.prepend(chip));
    expect(box.closest("form")!.querySelector<HTMLButtonElement>('button[type="submit"]')!.disabled).toBe(false);
    const stray = chip.cloneNode(true) as HTMLElement;
    stray.dataset.quoteId = "999999";
    type(box, () => box.append(stray));
    expect(box.querySelector('[data-quote-id="999999"]')).toBeNull();
    enter(box);
    expect(sent[0]!.quotes.map((one) => one.text)).toEqual(["Cops Surprise Husband"]);
    expect(sent[0]!.message).toBe(inlineQuote({ from: "title 2", text: "Cops Surprise Husband" }));
  });

  it("doesn't send on the Enter that picks an input method's word (WebKit: key 229)", () => {
    const box = mount();
    type(box, () => box.append("にほん"));
    enter(box, 229);
    expect(sent).toEqual([]);
    enter(box);
    expect(sent.map((one) => one.message)).toEqual(["にほん"]);
  });

  it("puts a message that didn't go back in the box, its quote with it (the server down: nothing typed is lost)", async () => {
    const box = mount();
    type(box, () => box.append("make it "));
    act(() => addQuote(CHAT, { from: "title 2", text: "Cops Surprise Husband" }));
    type(box, () => box.append("louder"));
    answer = Promise.resolve(false);
    enter(box);
    expect(sent).toHaveLength(1);
    expect(box.textContent).toBe("");
    await act(async () => {
      await answer;
    });
    expect(saved.at(-1)).toBe("make it  louder");
    expect(box.textContent).toMatch(/make it .*louder/u);
    expect(box.querySelectorAll("[data-quote-id]")).toHaveLength(1);
    // Sent again, it's the same message.
    answer = undefined;
    enter(box);
    expect(sent[1]!.quotes.map((one) => one.text)).toEqual(["Cops Surprise Husband"]);
    expect(sent[1]!.message).toBe(sent[0]!.message);
  });

  it("edits a queued instruction with both quotes in place, keeping the draft already being typed", () => {
    const box = mount("My new draft");
    const first = inlineQuote({ from: "title 2", text: "The arrest" });
    const other = inlineQuote({ from: "title 3", text: "The chase" });
    const message = "Replace " + first + " with " + other + " here";
    act(() => restoreQueued(CHAT, message, []));
    expect(box.querySelectorAll("[data-quote-id]")).toHaveLength(2);
    enter(box);
    expect(sent[0]!.message).toBe(message + "\nMy new draft");
  });

  it("copies a chip as its quote's words in quotation marks", () => {
    const box = mount();
    type(box, () => box.append("make "));
    act(() => addQuote(CHAT, { from: "title 2", text: "Cops Surprise Husband" }));
    type(box, () => box.append("punchier"));
    const range = document.createRange();
    range.selectNodeContents(box);
    window.getSelection()!.removeAllRanges();
    window.getSelection()!.addRange(range);
    const data = new DataTransfer();
    const event = new ClipboardEvent("copy", { bubbles: true, cancelable: true, clipboardData: data });
    act(() => void box.dispatchEvent(event));
    expect(event.defaultPrevented).toBe(true);
    expect(data.getData("text/plain")).toBe("make “Cops Surprise Husband” punchier");
  });
});

describe("the model menu", () => {
  it("opens a new project on Opus 5.6 whatever another project picked, and shows a project's own pick (Sphe, Nov 16)", async () => {
    const { useModelChoice } = await import("../lib/models");
    // The menu asks the server for the pick once; none here.
    const fetched = globalThis.fetch;
    globalThis.fetch = (() => new Promise(() => {})) as typeof fetch;
    act(() => useModelChoice.setState({ revision: "claude-sonnet-5-6", effort: "medium", edit_effort: "high", projects: { old: "claude-fable-5-2" } }, true));
    const container = document.createElement("div");
    document.body.append(container);
    root = createRoot(container);
    const menu = (project: string, editChat: boolean) => {
      act(() => root.render(<ChatComposer chat={CHAT} running={false} disabled={false} placeholder="Ask" project={project} editChat={editChat} revising={!editChat} onSend={() => true} onStop={() => {}} />));
      return container.querySelector('[aria-haspopup="menu"]')!.textContent;
    };
    expect(menu("old", true)).toContain("Fable 5.2");
    expect(menu("new", true)).toContain("Opus 5.6");
    expect(menu("new", false)).toContain("Opus 5.6");
    // Picked before Sonnet 5.6 was out: it goes on to it, never back to Opus.
    const { readChoice } = await import("@edit/types/models");
    act(() => useModelChoice.setState(readChoice({ revision: "claude-sonnet-5-5", projects: { before: "claude-sonnet-5-5" } }), true));
    expect(menu("before", true)).toContain("Sonnet 5.6");
    expect(menu("before", false)).toContain("Sonnet 5.6");
    globalThis.fetch = fetched;
  });

  it("shows optional providers only when their CLI is ready, and keeps Codex at Low", async () => {
    const { useModelChoice } = await import("../lib/models");
    const { useAgent } = await import("../lib/agent");
    const fetched = globalThis.fetch;
    globalThis.fetch = (() => new Promise(() => {})) as typeof fetch;
    act(() => {
      useAgent.setState({ status: { ready: true, opencode: { ready: false }, codex: { ready: true } } });
      useModelChoice.setState({ revision: "claude-sonnet-5-6", effort: "medium", edit_effort: "high", projects: { p: "codex/gpt-6.3-astra" } }, true);
    });
    const container = document.createElement("div");
    document.body.append(container);
    root = createRoot(container);
    act(() => root.render(<ChatComposer chat={CHAT} running={false} disabled={false} placeholder="Ask" project="p" editChat onSend={() => true} onStop={() => {}} />));
    const pill = container.querySelector<HTMLButtonElement>('[aria-haspopup="menu"]')!;
    expect(pill.textContent).toContain("GPT-6.3 Astra");
    expect(pill.textContent).toContain("Low");
    act(() => pill.click());
    const items = [...container.querySelectorAll('[role="menuitemradio"]')].map((one) => one.textContent ?? "");
    expect(items.some((text) => text.includes("GPT-6.3 Astra"))).toBe(true);
    expect(items.some((text) => text.includes("DeepSeek"))).toBe(false);
    expect(items.some((text) => text.includes("Low"))).toBe(false);
    globalThis.fetch = fetched;
    act(() => useAgent.setState({ status: null }));
  });
});
