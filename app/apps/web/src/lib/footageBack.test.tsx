// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

import { api } from "./api";
import { useFootageBack } from "./footageBack";
import { useEditor } from "./store";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let root: Root | null = null;
const close = () => {
  act(() => root?.unmount());
  root = null;
};
afterEach(() => {
  close();
  vi.restoreAllMocks();
});

function Opened() {
  useFootageBack();
  return null;
}
async function open(id: string) {
  useEditor.setState({ project: { id } as never, cloud: null, scriptJob: null });
  root = createRoot(document.createElement("div"));
  act(() => root!.render(<Opened />));
  await act(async () => { for (let n = 0; n < 5; n++) await Promise.resolve(); });
}

describe("useFootageBack", () => {
  it("brings cleared footage back as the project opens, asking nothing", async () => {
    vi.spyOn(api, "footageCleared").mockResolvedValue({ cleared: { at: 1, media: [] }, job: null });
    const back = vi.spyOn(api, "bringFootageBack").mockResolvedValue({ started: true });
    await open("p0");
    expect(back).toHaveBeenCalledWith("p0");
  });

  it("starts nothing for a project whose footage is there, or already coming back", async () => {
    const back = vi.spyOn(api, "bringFootageBack").mockResolvedValue({ started: true });
    const asked = vi.spyOn(api, "footageCleared").mockResolvedValue({ cleared: null, job: null });
    await open("p1");
    close();
    const job = { state: "downloading", back: true, files: [] };
    asked.mockResolvedValue({ cleared: { at: 1, media: [] }, job: job as never });
    await open("p2");
    expect(back).not.toHaveBeenCalled();
    expect(useEditor.getState().scriptJob).toEqual(job);
  });

  it("one that ends with some of it missing leaves no failure over the picture", async () => {
    vi.spyOn(api, "footageCleared").mockResolvedValue({ cleared: null, job: null });
    await open("p3");
    act(() => useEditor.setState({ scriptJob: { state: "failed", back: true, files: [], error: "x" } as never }));
    expect(useEditor.getState().scriptJob).toBeNull();
  });
});
