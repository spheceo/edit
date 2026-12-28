// Common, offline editor mount. The script API is local to each test.
// The surrounding chat and machine panels also ask the server directly.
import { act, type ReactNode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, vi } from "vitest";

// Motion handles animations itself. happy-dom rejects cancelled animations.
delete (Element.prototype as { animate?: unknown }).animate;

const pending = () => new Promise<never>(() => {});
let root: Root | undefined;

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("fetch", pending);
  localStorage.clear();
});

afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  document.body.replaceChildren();
  vi.unstubAllGlobals();
});

export function mountEditor(page: ReactNode) {
  const container = document.createElement("div");
  document.body.append(container);
  const rendered = createRoot(container);
  root = rendered;
  act(() => rendered.render(page));
  return container;
}

export function quietApi(real: typeof import("../api")) {
  const quiet = Object.fromEntries(Object.entries(real).map(([name, value]) => [name, typeof value === "function" ? pending : value]));
  return { ...quiet, message: real.message, previewSrc: real.previewSrc, onReviews: () => () => {} };
}
