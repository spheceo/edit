// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import { closeImageViewer, editImage, ImageViewer, imagesAround, pictureName } from "./ImageViewer";

// happy-dom's Web Animations reject when cancelled; motion animates by itself without them.
delete (Element.prototype as { animate?: unknown }).animate;

const settle = () => act(() => new Promise((done) => setTimeout(done, 250)));

describe("which addresses are Edit's images", () => {
  it("takes this server's image routes and image files, as localhost or 127.0.0.1", () => {
    expect(editImage("/api/thumbnails/tmx23634x-7cq5vi/images/auviy6n4")).toBe("/api/thumbnails/tmx23634x-7cq5vi/images/auviy6n4");
    expect(editImage(`${location.origin}/api/ideas/i1/chat-images/c1`)).toBe("/api/ideas/i1/chat-images/c1");
    expect(editImage("/api/projects/p1/chat-pictures/0123.png")).toBe("/api/projects/p1/chat-pictures/0123.png");
    expect(editImage("/api/projects/p1/frame/120")).toBe("/api/projects/p1/frame/120");
    expect(editImage("/api/writer/scripts/s1/finds/frames/f.jpg")).toBe("/api/writer/scripts/s1/finds/frames/f.jpg");
    expect(editImage("/api/thumbnails/t1/render?at=2")).toBe("/api/thumbnails/t1/render?at=2");
    expect(editImage("/api/thumbnails/assets/a1/file")).toBe("/api/thumbnails/assets/a1/file");
    expect(editImage("/some/still.PNG")).toBe("/some/still.PNG");
  });

  it("leaves everything else a link: other sites, Edit's pages and API, videos", () => {
    expect(editImage("https://www.youtube.com/watch?v=x")).toBeNull();
    expect(editImage("https://i.ytimg.com/vi/x/hq.jpg")).toBeNull();
    expect(editImage("https://docs.google.com/document/d/1")).toBeNull();
    expect(editImage("/api/thumbnails/t1")).toBeNull();
    expect(editImage("/api/thumbnails/t1/images")).toBeNull();
    expect(editImage("/api/projects/p1/media/m1/proxy")).toBeNull();
    expect(editImage("/ideas/i1")).toBeNull();
    expect(editImage("mailto:a@b.c")).toBeNull();
    expect(editImage(null)).toBeNull();
  });
});

it("names a saved picture by its words and its kind", () => {
  expect(pictureName("The opening frame", "image/jpeg")).toBe("The opening frame.jpg");
  expect(pictureName("ref.webp", "image/webp")).toBe("ref.webp");
  expect(pictureName("", "", "/x/y.gif")).toBe("Picture.gif");
});

describe("a click on a picture or an image link", () => {
  let root: Root;
  let page: HTMLDivElement;
  beforeEach(() => {
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    page = document.createElement("div");
    document.body.append(page);
    root = createRoot(page);
  });
  afterEach(() => {
    act(() => closeImageViewer());
    act(() => root.unmount());
    page.remove();
  });

  const viewer = () => document.querySelector<HTMLElement>('[role="dialog"][aria-modal="true"]');
  const shown = () => viewer()?.querySelector("img")?.getAttribute("src") ?? null;
  const click = (element: Element, init: MouseEventInit = {}) => {
    const event = new MouseEvent("click", { bubbles: true, cancelable: true, button: 0, ...init });
    act(() => void element.dispatchEvent(event));
    return event;
  };
  const key = (name: string) => act(() => void window.dispatchEvent(new KeyboardEvent("keydown", { key: name, bubbles: true, cancelable: true })));

  function render(chat: React.ReactNode) {
    act(() =>
      root.render(
        <>
          {chat}
          <ImageViewer />
        </>,
      ),
    );
  }

  it("opens a chat's picture over the page, steps through the chat's others, and closes on Esc", async () => {
    render(
      <div data-image-group>
        <a href="/api/thumbnails/t1/images/a" target="_blank" rel="noreferrer" data-view-image="/api/thumbnails/t1/images/a" data-image-name="Kitchen wide.png">
          <img src="/api/thumbnails/t1/images/a" alt="Kitchen wide.png" />
        </a>
        <p>
          The frame: <a href="/api/projects/p1/frame/12">frame 12</a>, and <a href="https://www.youtube.com/watch?v=x">the video</a>
        </p>
        <img src="/api/projects/p1/chat-pictures/b.png" alt="The opening frame" />
        <img src="/avatar.png" alt="" />
      </div>,
    );
    const outside = document.createElement("button");
    document.body.append(outside);
    outside.focus();

    const event = click(page.querySelector("a img")!);
    expect(event.defaultPrevented).toBe(true);
    expect(shown()).toBe("/api/thumbnails/t1/images/a");
    expect(viewer()!.textContent).toContain("Kitchen wide");
    expect(viewer()!.textContent).not.toContain(".png");
    expect(viewer()!.textContent).toContain("1 of 3");
    expect(viewer()!.contains(document.activeElement)).toBe(true);

    key("ArrowRight");
    expect(shown()).toBe("/api/projects/p1/frame/12");
    key("ArrowRight");
    expect(shown()).toBe("/api/projects/p1/chat-pictures/b.png");
    key("ArrowRight"); // the last: it stays
    expect(shown()).toBe("/api/projects/p1/chat-pictures/b.png");
    act(() => viewer()!.querySelector<HTMLButtonElement>('[aria-label="Previous image"]')!.click());
    expect(shown()).toBe("/api/projects/p1/frame/12");

    key("Escape");
    await settle();
    expect(viewer()).toBeNull();
    expect(document.activeElement).toBe(outside);
    outside.remove();
  });

  it("closes on a click outside the picture and on ✕", async () => {
    render(<img data-view-image="" src="/api/ideas/i1/images/x" alt="Reference" />);
    click(page.querySelector("img")!);
    expect(shown()).toBe("/api/ideas/i1/images/x");
    expect(viewer()!.querySelector('[aria-label="Previous image"]')).toBeNull(); // one picture: no arrows, no count
    act(() => void viewer()!.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true })));
    await settle();
    expect(viewer()).toBeNull();

    click(page.querySelector("img")!);
    act(() => viewer()!.querySelector<HTMLButtonElement>('[aria-label="Close"]')!.click());
    await settle();
    expect(viewer()).toBeNull();
  });

  it("leaves other links, decoration, controls and ⌘-clicks as they were", () => {
    let picked = 0;
    render(
      <div data-image-group>
        <a href="https://docs.google.com/document/d/1" target="_blank" rel="noreferrer">
          The Doc
        </a>
        <img src="/avatar.png" alt="" />
        <button type="button" onClick={() => picked++}>
          <img src="/api/thumbnails/t1/render?at=1" alt="Version 1" />
        </button>
        <a href="/api/projects/p1/frame/3">frame 3</a>
      </div>,
    );
    expect(click(page.querySelector('a[href^="https"]')!).defaultPrevented).toBe(false);
    expect(click(page.querySelector('img[alt=""]')!).defaultPrevented).toBe(false);
    expect(click(page.querySelector('img[alt="Version 1"]')!).defaultPrevented).toBe(false);
    expect(picked).toBe(1);
    expect(click(page.querySelector('a[href*="frame"]')!, { metaKey: true }).defaultPrevented).toBe(false);
    expect(viewer()).toBeNull();
  });

  it("gathers a group's pictures once each, in order", () => {
    render(
      <div data-image-group>
        <a href="/api/ideas/i1/images/a">a</a>
        <img src="/api/ideas/i1/images/a" alt="A again" />
        <a href="/api/ideas/i1/images/b" title="B">
          b
        </a>
      </div>,
    );
    const found = imagesAround(page.querySelector('a[title="B"]')!)!;
    expect(found.images.map((one) => one.src)).toEqual(["/api/ideas/i1/images/a", "/api/ideas/i1/images/b"]);
    expect(found.at).toBe(1);
    expect(found.images[1]!.name).toBe("B");
  });
});
