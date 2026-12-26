// @vitest-environment happy-dom
import { afterEach, expect, it, vi } from "vitest";

import { exportLessons } from "./files";
import { useEditor } from "./store";

afterEach(() => vi.unstubAllGlobals());

it("exports a channel's lessons, says where the zip is and offers to show it", async () => {
  const asked: { url: string; body: unknown }[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string, init?: RequestInit) => {
      asked.push({ url: String(url), body: init?.body === undefined ? undefined : JSON.parse(String(init.body)) });
      return new Response(JSON.stringify({ path: "/home/a/Downloads/Ted lessons.zip", name: "Ted lessons.zip", missing: [] }), { headers: { "content-type": "application/json" } });
    }),
  );
  useEditor.setState({ toasts: [] });
  await exportLessons(["ch-1"], "Ted");
  expect(asked).toEqual([{ url: "/api/lessons/export", body: { channels: ["ch-1"] } }]);
  const said = useEditor.getState().toasts;
  expect(said.map((one) => one.text)).toEqual(["Exporting Ted's lessons. It takes a minute or two.", "Saved to Downloads as Ted lessons.zip"]);
  expect(said[1]!.action).toBeDefined();
});
