// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";

import { api, type ScriptChanges } from "../lib/api";
import { useEditor } from "../lib/store";
import type { Project } from "../lib/types";
import { DocChangesButton } from "./DocChangesBar";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

it("ignores a previous project's Doc when it answers after a switch", async () => {
  const empty: ScriptChanges = { doc: "", ranges: [], narration: [], added: [], removed: [] };
  let finish!: (changes: ScriptChanges) => void;
  const read = vi.spyOn(api, "scriptChanges").mockResolvedValue(empty)
    .mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
  const choose = (id: string) => useEditor.setState({ project: { id, script: { source: "https://docs.google.com/document/d/" + id } } as Project });
  const box = document.createElement("div");
  const root = createRoot(box);
  try {
    choose("first");
    await act(async () => root.render(<DocChangesButton />));
    await act(async () => choose("second"));
    expect(read.mock.calls.map(([id]) => id)).toEqual(["first", "second"]);
    await act(async () => finish({ ...empty, added: [{ after: null, block: "old" }] }));
    expect(box.textContent).toBe("");
  } finally {
    act(() => root.unmount());
    read.mockRestore();
    useEditor.setState({ project: null });
  }
});
