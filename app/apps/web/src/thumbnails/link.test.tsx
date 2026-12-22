// @vitest-environment happy-dom
// The thumbnail's one review link: Share, then Copy link, and Update link only while the link shows something else.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

import type { Design, Thumbnail } from "../lib/thumbnails";
import { linkShows, ReviewLink, sameDesign } from "./page";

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

it("the link is behind once a version is changed, added, removed or named otherwise", () => {
  const design = (text: string) => ({ layers: [{ id: "a", kind: "text", text }] }) as unknown as Design;
  const thumb = (change: Partial<Thumbnail>) => ({ design: design("ONE"), ...change }) as Thumbnail;
  const version = (id: string, name: string, text: string) => ({ id, name, design: design(text), at: 1, by: "Sphe" });
  const alone = { url: "u", pictures: [{ design: design("ONE") }] };
  expect(linkShows(thumb({ review: alone }))).toBe(true);
  expect(linkShows(thumb({ review: { url: "u" } }))).toBe(false);
  expect(linkShows(thumb({ review: alone, design: design("TWO") }))).toBe(false);
  const two = { versions: [version("1", "V1", "ONE"), version("2", "V2", "old")], activeVersion: "2", design: design("TWO") };
  const both = { url: "u", pictures: [{ id: "1", name: "V1", design: design("ONE") }, { id: "2", name: "V2", design: design("TWO") }] };
  expect(linkShows(thumb({ ...two, review: alone }))).toBe(false);
  // The one being worked on is as it stands, whichever is being looked at.
  expect(linkShows(thumb({ ...two, review: both }))).toBe(true);
  expect(linkShows(thumb({ ...two, versions: [version("2", "V1", "TWO")], review: both }))).toBe(false);
  // One with nothing on it yet isn't on the link.
  expect(linkShows(thumb({ ...two, versions: [...two.versions, { ...version("3", "V3", ""), design: { layers: [] } as unknown as Design }], review: both }))).toBe(true);
});
