// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

import { api } from "../lib/api";
import { YoutubeGroup } from "./AppMenu";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const off = { on: false, chrome: true, profile: null, allowed: null, problem: null };
const on = { on: true, chrome: true, profile: { dir: "Default", name: "Me", signedIn: true }, allowed: true, problem: null };

let node: HTMLDivElement;
let root: Root;
beforeEach(() => {
  node = document.createElement("div");
  document.body.append(node);
  root = createRoot(node);
});
afterEach(() => {
  act(() => root.unmount());
  node.remove();
  vi.restoreAllMocks();
});
const show = () => act(async () => root.render(<YoutubeGroup />));
const buttons = () => [...node.querySelectorAll("button")].map((one) => one.textContent);
const press = (name: string) => act(async () => [...node.querySelectorAll("button")].find((one) => one.textContent === name)!.click());

it("is off until it's turned on, and can be turned off again", async () => {
  vi.spyOn(api, "youtubeSignIn").mockResolvedValue(off);
  const check = vi.spyOn(api, "checkYoutubeSignIn").mockResolvedValue(on);
  vi.spyOn(api, "turnOffYoutubeSignIn").mockResolvedValue(off);
  await show();
  expect(buttons()).toEqual(["Turn on"]);
  expect(check).not.toHaveBeenCalled();
  await press("Turn on");
  expect(node.textContent).toContain("Using Chrome’s “Me” profile.");
  expect(buttons()).toEqual(["Turn off"]);
  await press("Turn off");
  expect(buttons()).toEqual(["Turn on"]);
});

it("says why it couldn't be turned on, and can check one that stopped working", async () => {
  vi.spyOn(api, "youtubeSignIn").mockResolvedValue(off);
  vi.spyOn(api, "checkYoutubeSignIn").mockResolvedValue({ ...off, allowed: false, problem: "None of Chrome's profiles is signed in to YouTube." });
  await show();
  await press("Turn on");
  expect(node.textContent).toContain("None of Chrome's profiles is signed in to YouTube.");
  expect(buttons()).toEqual(["Turn on"]);
  act(() => root.unmount());
  root = createRoot(node);
  vi.spyOn(api, "youtubeSignIn").mockResolvedValue({ ...on, profile: null });
  await show();
  expect(buttons()).toEqual(["Check", "Turn off"]);
});
