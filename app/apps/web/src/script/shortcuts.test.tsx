// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { Modal } from "../components/ui";
import { Shortcuts } from "./shortcuts";
import { Dialog } from "./ui";

delete (Element.prototype as { animate?: unknown }).animate;
beforeEach(() => { vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true); });
afterEach(() => { vi.unstubAllGlobals(); });

const press = (key: string, target: EventTarget = window) => act(() => {
  target.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }));
});

it("uses the latest shortcut sheet state and ignores typing a question", () => {
  const root = createRoot(document.createElement("div"));
  const change = vi.fn();
  const show = (open: boolean) => act(() => root.render(<Shortcuts groups={[]} open={open} onOpenChange={change} />));
  try {
    show(false);
    press("?");
    expect(change).toHaveBeenLastCalledWith(true);
    show(true);
    press("?");
    expect(change).toHaveBeenLastCalledWith(false);
    const input = document.body.appendChild(document.createElement("input"));
    press("?", input);
    input.remove();
    expect(change).toHaveBeenCalledTimes(2);
  } finally {
    act(() => root.unmount());
  }
});

it("Escape closes only the top dialog across script and shared controls", () => {
  const container = document.body.appendChild(document.createElement("div"));
  const root = createRoot(container);
  const script = vi.fn();
  const shared = vi.fn();
  const show = (top: boolean) => act(() => root.render(<>
    <Dialog open title="Script" onClose={script}><button data-autofocus>One</button><button>Two</button></Dialog>
    <Modal open={top} onClose={shared}><button>Choose</button></Modal>
  </>));
  try {
    show(false);
    show(true);
    press("Escape");
    expect(shared).toHaveBeenCalledTimes(1);
    expect(script).not.toHaveBeenCalled();
    show(false);
    const [first, last] = container.querySelectorAll("button");
    last!.focus();
    press("Tab", last!);
    expect(document.activeElement).toBe(first);
    press("Escape");
    expect(script).toHaveBeenCalledTimes(1);
  } finally {
    act(() => root.unmount());
    container.remove();
  }
});
