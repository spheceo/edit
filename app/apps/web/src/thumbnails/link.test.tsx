// @vitest-environment happy-dom
// The thumbnail's one review link: Share, then Copy link, and Update link only while the link shows something else.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

import type { Design } from "../lib/thumbnails";
import { ReviewLink, sameDesign } from "./page";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let node: HTMLElement;
let root: Root;
beforeEach(() => {
  node = document.createElement("div");
  root = createRoot(node);
});
afterEach(() => act(() => root.unmount()));

const words = () => [...node.querySelectorAll("button")].map((one) => one.textContent?.trim());
const press = (label: string) => act(async () => [...node.querySelectorAll("button")].find((one) => one.textContent?.includes(label))!.click());

it("puts it up once, then only copies the link", async () => {
  const onLink = vi.fn(async () => true);
  act(() => root.render(<ReviewLink disabled={false} link={null} behind={false} onLink={onLink} />));
  expect(words()).toEqual(["Share"]);
  await press("Share");
  expect(onLink).toHaveBeenLastCalledWith(false);
  act(() => root.render(<ReviewLink disabled={false} link="https://x/r/1" behind={false} onLink={onLink} />));
  expect(words()).toEqual(["Link copied"]);
});

it("offers Update link beside Copy link while the link shows something else", async () => {
  const onLink = vi.fn(async () => true);
  act(() => root.render(<ReviewLink disabled={false} link="https://x/r/1" behind={false} onLink={onLink} />));
  expect(words()).toEqual(["Copy link"]);
  act(() => root.render(<ReviewLink disabled={false} link="https://x/r/1" behind onLink={onLink} />));
  expect(words()).toEqual(["Update link", "Copy link"]);
  await press("Update link");
  expect(onLink).toHaveBeenLastCalledWith(true);
  act(() => root.render(<ReviewLink disabled={false} link="https://x/r/1" behind={false} onLink={onLink} />));
  expect(words()).toEqual(["Updated", "Copy link"]);
});

it("tells a layout from another by what's in it, not the order it came in", () => {
  const one = { layers: [{ id: "a", x: 1, adjust: { exposure: 1, warmth: 2 } }] } as unknown as Design;
  const same = { layers: [{ adjust: { warmth: 2, exposure: 1 }, x: 1, id: "a", quality: undefined }] } as unknown as Design;
  expect(sameDesign(one, same)).toBe(true);
  expect(sameDesign(one, { layers: [{ ...one.layers[0]!, x: 2 }] } as unknown as Design)).toBe(false);
});
