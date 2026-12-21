// @vitest-environment happy-dom
// A script whose archived footage is coming back, or partly can't (Sphe, Dec 21: "if we can find an alternate footage
// link we'll add it, if not then we just go on without it and dont want it to block us"): the script is worked on
// meanwhile, and the top bar's cloud says what's gone and takes a link to the same video.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { Archive } from "@edit/types/script";
import { missingFootage } from "../clips";
import type { Script } from "../types";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
delete (Element.prototype as { animate?: unknown }).animate;

const bring = vi.fn<(id: string, links?: Record<string, string>) => Promise<unknown>>(async () => ({}));
let fresh: Script;

vi.mock("../api", async (original) => {
  const real = await original<typeof import("../api")>();
  const quiet = Object.fromEntries(Object.entries(real).map(([name, value]) => [name, typeof value === "function" ? () => new Promise(() => {}) : value]));
  return { ...quiet, message: real.message, previewSrc: real.previewSrc, onReviews: () => () => {}, getScript: async () => fresh, bringScriptFootage: (id: string, links?: Record<string, string>) => bring(id, links) };
});

const { Editor } = await import("../editor");

const gone = { id: "4000", title: "Interview", startMs: 4_000, durationMs: 6_000, why: "This video is private." };
const archive = (over: Partial<Archive>): Archive => ({ archived: false, coming: false, preview: true, missing: [], ...over });
const script = (over: Archive): Script =>
  ({
    id: "11111111-2222-3333-4444-555555555555",
    title: "A case",
    sourceKind: "compilation",
    sourceUrl: "",
    originalPath: "",
    status: "ready",
    stage: "",
    progress: 1,
    error: null,
    durationMs: 10_000,
    words: ["Hi,", "I'm", "Detective", "Smith."].map((text, index) => ({ id: `w${index}`, text, startMs: index * 1_000, endMs: index * 1_000 + 500 })),
    clips: [
      { id: "c1", startMs: 0, endMs: 3_000 },
      { id: "n1", startMs: 0, endMs: 2_000, kind: "cut-in", narration: "He said he was home." },
      { id: "c2", startMs: 3_000, endMs: 7_000 },
    ],
    overview: [],
    revision: 1,
    updatedAt: 1,
    createdAt: 1,
    archive: over,
  }) as unknown as Script;

let root: Root | null = null;
const show = (over: Archive, onChange: (next: Script) => void = () => {}) => {
  const container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  act(() => root!.render(<Editor script={script(over)} onChange={onChange} onBack={() => {}} />));
};
afterEach(() => {
  act(() => root?.unmount());
  root = null;
  document.body.innerHTML = "";
  vi.clearAllMocks();
});
const button = (name: string) => [...document.querySelectorAll("button")].find((one) => one.textContent?.trim() === name);

describe("a script's archived footage", () => {
  it("says which clips are black, and when they play, and nothing of a recording the script doesn't use", () => {
    const { clips } = script(archive({}));
    const missing = archive({ missing: [gone, { ...gone, id: "8000", title: "Unused", startMs: 8_000, durationMs: 2_000 }] });
    expect(missingFootage(missing, clips)).toEqual([
      { id: "cloud:4000", name: "Interview", path: "4000", why: "This video is private.", link: true, clips: 1, at: [[6, 9]] },
    ]);
    // Not written yet: everything missing is said.
    expect(missingFootage(missing, [])).toHaveLength(2);
    expect(missingFootage(undefined, clips)).toEqual([]);
  });

  it("holds nothing up while it comes back", () => {
    show(archive({ archived: true, coming: true, doing: "Interview · 2 of 3", preview: false }));
    expect(document.querySelector("[aria-label='Footage coming']")?.textContent).toContain("Interview · 2 of 3");
    expect(document.body.textContent).toContain("The footage is coming back.");
    expect(document.querySelector('[role="textbox"][aria-label="Message the agent"]')?.getAttribute("aria-disabled")).toBe("false");
    expect(button("Go on without it")).toBeUndefined();
  });

  it("takes a link for what can't come, and says it's being fetched", async () => {
    const onChange = vi.fn();
    fresh = script(archive({ coming: true, missing: [{ ...gone, coming: true }] }));
    show(archive({ missing: [gone] }), onChange);
    const note = document.querySelector("[aria-label='Footage missing']")!;
    expect(note.textContent).toContain("1 clip, 0:03 of the script");
    act(() => button("Use another link")!.click());
    const input = note.querySelector("input")!;
    act(() => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "https://youtu.be/dQw4w9WgXcQ");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await act(async () => button("Use it")!.click());
    expect(bring).toHaveBeenCalledWith("11111111-2222-3333-4444-555555555555", { "4000": "https://youtu.be/dQw4w9WgXcQ" });
    expect(onChange).toHaveBeenCalledWith(fresh);
  });
});
