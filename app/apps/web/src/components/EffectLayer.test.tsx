// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

import { useEffects } from "../lib/effects";
import { useEditor } from "../lib/store";
import type { Project } from "../lib/types";
import { EffectLayer } from "./EffectLayer";

const PROJECT = {
  id: "p1", name: "One", settings: { width: 1280, height: 720, fps: 30 }, tracks: [{ id: "v1", kind: "video" }],
  media: [{ id: "m1", name: "grade", path: "/grade.mp4", kind: "video", effect: "grade", effect_key: "old" }],
  clips: [{ id: "c1", type: "video", media: "m1", track: "v1", start: 0, duration: 60, source_in: 0, speed: 1 }],
} as unknown as Project;

// No page loads here: the frame's window stands in for the effect's, hearing the playhead's moment.
const page = { postMessage: vi.fn() };
Object.defineProperty(HTMLIFrameElement.prototype, "contentWindow", { get: () => page });
Object.defineProperty(HTMLIFrameElement.prototype, "src", { set() {} });

let root: Root | null = null;
let container: HTMLDivElement;

beforeEach(() => {
  vi.stubGlobal("ResizeObserver", class { constructor(private told: () => void) {} observe() { this.told(); } disconnect() {} });
  container = document.createElement("div");
  document.body.append(container);
  Object.defineProperties(container, { clientWidth: { value: 640 }, clientHeight: { value: 360 } });
});
afterEach(async () => {
  await act(async () => root?.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

it("never shows an effect's page that was refused WebGL: it would play without its grade over an export that has it (#205)", async () => {
  useEditor.setState({ project: PROJECT });
  useEffects.setState({ project: "p1", effects: [{ name: "grade", changed: 5, page: "about:blank", key: "new" }] });
  root = createRoot(container);
  await act(async () => root!.render(<EffectLayer wrap={container} />));
  const frame = container.querySelector("iframe")!;
  const says = (edit: object) => act(async () => {
    const event = new MessageEvent("message", { data: { edit } });
    Object.defineProperty(event, "source", { value: page });
    window.dispatchEvent(event);
    await new Promise((resolve) => setTimeout(resolve, 40));
  });
  expect(frame.style.visibility).toBe("hidden");
  await says({ refused: true });
  await says({ ready: true, duration: 2 });
  expect(frame.style.visibility).toBe("hidden");
  // Refused webgl2, then given webgl: it's drawn after all.
  await says({ refused: false });
  expect(frame.style.visibility).toBe("visible");
});
