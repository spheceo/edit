import { afterEach, describe, expect, it, vi } from "vitest";

import { getScript, startBuild, startRevision } from "../script/api";
import { addChatPicture, ideasApi } from "./ideas";
import { addPicture, thumbnailsApi } from "./thumbnails";

afterEach(() => vi.unstubAllGlobals());

describe.each([
  ["Ideas", () => ideasApi.chat("same", "Hello")],
  ["Thumbnails", () => thumbnailsApi.chat("same", "Hello", [])],
  ["Scripts", () => getScript("same")],
] as const)("%s requests", (_, ask) => {
  it("shows the server's error without resending", async () => {
    const fetch = vi.fn(async () => Response.json({ error: "Still saving" }, { status: 409 }));
    vi.stubGlobal("fetch", fetch);
    await expect(ask()).rejects.toThrow("Still saving");
    expect(fetch).toHaveBeenCalledTimes(1);
  });

  it("doesn't mistake the proxy's HTML for a successful delivery", async () => {
    vi.stubGlobal("fetch", async () => new Response("<html>Restarting</html>"));
    await expect(ask()).rejects.toThrow("Edit didn't answer");
  });

  it("leaves a lost connection identifiable", async () => {
    vi.stubGlobal("fetch", async () => { throw new TypeError("offline"); });
    await expect(ask()).rejects.toBeInstanceOf(TypeError);
  });
});

it.each([["an empty page", ""], ["an unrelated JSON reply", "{}"]])("requires confirmation of a team message after %s", async (_, page) => {
  const fetch = vi.fn(async () => new Response(page));
  vi.stubGlobal("fetch", fetch);
  await expect(ideasApi.chat("i", "Hello")).rejects.toThrow("confirm");
  await expect(thumbnailsApi.chat("t", "Hello", [])).rejects.toThrow("confirm");
  await expect(startBuild("s", "Hello")).rejects.toThrow("confirm");
  await expect(startRevision("s", "Hello", { selected: [], picked: null, playheadMs: null })).rejects.toThrow("confirm");
  expect(fetch).toHaveBeenCalledTimes(4);
});

it("sends a remote chat once on the selected machine, with its version and pictures", async () => {
  const fetch = vi.fn(async () => Response.json({ ok: true }));
  vi.stubGlobal("fetch", fetch);
  await thumbnailsApi.chat("a/b", "Use this", ["one"], "old", "mini-12345");
  expect(fetch).toHaveBeenCalledWith("/api/devices/mini-12345/api/thumbnails/a%2Fb/chat", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ text: "Use this", images: ["one"], version: "old" }),
  });
});

it("accepts a successful delete with no body", async () => {
  vi.stubGlobal("fetch", async () => new Response(null, { status: 204 }));
  await expect(ideasApi.remove("a")).resolves.toBeUndefined();
});

const upload = vi.hoisted(() => vi.fn());
vi.mock("./chatFiles", async (original) => ({ ...(await original<typeof import("./chatFiles")>()), postFile: upload }));

it("keeps each chat's image reference and passes progress and cancellation through", async () => {
  const file = new File(["pixels"], "a b.png", { type: "image/png" });
  const signal = new AbortController().signal;
  const progress = vi.fn();
  const image = { id: "picture", key: "edit/ideas/i/picture", name: file.name };
  upload.mockResolvedValue({ image });
  expect(await addChatPicture("i", file, progress, signal)).toEqual(image);
  expect(await addPicture("t", file, progress, signal, "mini-12345")).toBe("picture");
  expect(upload.mock.calls).toEqual([
    ["/api/ideas/i/chat-images?name=a%20b.png", file, progress, signal, { "content-type": file.type }, undefined],
    ["/api/thumbnails/t/images?name=a%20b.png", file, progress, signal, { "content-type": file.type }, "mini-12345"],
  ]);
  upload.mockResolvedValueOnce({});
  await expect(addChatPicture("i", file, progress, signal)).rejects.toThrow("didn't confirm");
});
