/**
 * One image viewer for the whole app (Sphe, Dec 2: "when we click on images, say
 * in the chats … they should be modals and not redirect me" to the raw
 * /api/…/images/… address, in a browser or Edit's window, whose links out go to
 * the default browser). A picture opens over the page, fit to the screen; Esc,
 * a click outside it or ✕ closes it; ← → (and the arrows on screen) step
 * through the other pictures of its group; Copy and Save sit in the corner.
 *
 * What opens it, all through one click listener on the document (so a new
 * place that shows an image gets it without wiring):
 * - anything marked `data-view-image="<src>"` (`data-image-name` its name):
 *   a chat's sent pictures, an agent's picture, an idea's pictures;
 * - a link whose address is an image Edit serves (an /api/… image route, or a
 *   file ending .png/.jpg/…) on this server: an agent's [frame](/api/…) link,
 *   Script mode's found-clip frames;
 * - a bare <img> with words (alt) inside a `data-image-group`, not inside a
 *   button or link (a chat's transcript).
 * Its group is the nearest `data-image-group` (a chat: every picture in it, in
 * order). A click with ⌘/Ctrl/Shift/Alt or the middle button keeps the
 * browser's own (a new tab), and a click something already handled
 * (preventDefault) is left alone: pick-this-thumbnail tiles, the timeline and
 * the editors stay as they are.
 */

import { ChevronLeft, ChevronRight, Copy, Download, ImageDown, X } from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import { useEffect, useRef, useState, type MouseEvent as ReactMouseEvent, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { create } from "zustand";

import { copyImage, pngOf, saveFile } from "../lib/files";
import { useEditor } from "../lib/store";
import { Loader } from "./Logo";
import { openMenu, type MenuItem } from "./ContextMenu";
import { cx, escapeCloses } from "./ui";

export type ViewedImage = { src: string; name: string };

const useViewer = create<{ images: ViewedImage[]; at: number; open: boolean }>(() => ({ images: [], at: 0, open: false }));

/** Opens the viewer on `images`, at `at`. */
export function viewImages(images: ViewedImage[], at = 0): void {
  if (images.length === 0) return;
  useViewer.setState({ images, at: Math.max(0, Math.min(at, images.length - 1)), open: true });
}

export const closeImageViewer = (): void => useViewer.setState({ open: false });

/** Edit's image routes (the server's: thumbnails, ideas, chat pictures, frames, research, found-clip frames). */
const IMAGE_ROUTE =
  /^\/api\/(?:thumbnails\/(?:assets\/[^/]+\/file|[^/]+\/(?:images\/[^/]+|render))|ideas\/[^/]+\/(?:chat-)?images\/[^/]+|projects\/[^/]+\/(?:chat-pictures\/[^/]+|frame\/[^/]+|research\/[^/]+\/image)|writer\/scripts\/[^/]+\/finds\/frames\/[^/]+)$/;
const IMAGE_FILE = /\.(?:png|jpe?g|webp|gif|avif|bmp|svg)$/i;
const LOOPBACK = new Set(["localhost", "127.0.0.1", "::1", "[::1]"]);

/** `href` as this page's own address of an image Edit serves, or null (another site's page, a doc, a video). */
export function editImage(href: string | null | undefined): string | null {
  if (!href) return null;
  let url: URL;
  try {
    url = new URL(href, location.href);
  } catch {
    return null;
  }
  // This server, as localhost or 127.0.0.1 alike (an agent may write either).
  const here = url.origin === location.origin || (LOOPBACK.has(url.hostname) && LOOPBACK.has(location.hostname) && url.port === location.port && url.protocol === location.protocol);
  if (!here) return null;
  if (!IMAGE_ROUTE.test(url.pathname) && !IMAGE_FILE.test(url.pathname)) return null;
  return url.pathname + url.search;
}

/** One address for one picture however it's written (a link's path, an <img>'s full address). */
const local = (src: string): string => editImage(src) ?? src;

const nameIn = (element: Element): string => element.getAttribute("data-image-name") ?? element.querySelector("img")?.getAttribute("alt") ?? element.getAttribute("title") ?? "";

/** The image a click on `element` looks at, or null when it isn't one the viewer opens. */
function imageOf(element: Element): ViewedImage | null {
  const marked = element.getAttribute("data-view-image");
  if (marked !== null) {
    const src = marked || (element instanceof HTMLImageElement ? element.currentSrc || element.src : element.querySelector("img")?.src) || "";
    return src ? { src: local(src), name: element instanceof HTMLImageElement ? (element.getAttribute("data-image-name") ?? element.alt) : nameIn(element) } : null;
  }
  if (element instanceof HTMLAnchorElement) {
    if (element.hasAttribute("download")) return null;
    const src = editImage(element.getAttribute("href"));
    if (src === null) return null;
    const words = element.textContent?.trim() ?? "";
    return { src, name: nameIn(element) || (words.includes("/") ? "" : words) };
  }
  if (element instanceof HTMLImageElement) {
    // Only a picture with words in a group (a chat); one with alt="" is decoration (an avatar, a mark), one in a button or link is that control's.
    if (!element.alt || element.getAttribute("aria-hidden") === "true" || element.closest("[data-image-group]") === null) return null;
    if (element.parentElement?.closest("a, button, [role=button], [data-view-image], [contenteditable=true]")) return null;
    const src = element.currentSrc || element.src;
    return src ? { src: local(src), name: element.alt } : null;
  }
  return null;
}

/** What a click on `target` would open: the marked element, else the link, else the bare picture itself. */
function viewable(target: Element): Element | null {
  return target.closest("[data-view-image]") ?? target.closest("a[href]") ?? (target instanceof HTMLImageElement ? target : null);
}

/** The pictures of `element`'s group, in order (each once), and where `element`'s is among them. */
export function imagesAround(element: Element): { images: ViewedImage[]; at: number } | null {
  const own = imageOf(element);
  if (own === null) return null;
  const group = element.closest("[data-image-group]");
  if (group === null) return { images: [own], at: 0 };
  const images: ViewedImage[] = [];
  let at = -1;
  for (const one of group.querySelectorAll("[data-view-image], a[href], img")) {
    const image = imageOf(one);
    if (image === null) continue;
    const seen = images.findIndex((other) => other.src === image.src);
    if (one === element) at = seen === -1 ? images.length : seen;
    if (seen === -1) images.push(image);
  }
  return at === -1 ? { images: [own], at: 0 } : { images, at };
}

/** Opens the viewer on the picture `element` shows (with its group's). */
export function viewImageFrom(element: Element): boolean {
  const found = imagesAround(element);
  if (found === null) return false;
  viewImages(found.images, found.at);
  return true;
}

/** The document's click: a look-at-this picture or image link opens the viewer instead of the address. */
export function onImageClick(event: MouseEvent): void {
  if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
  if (!(event.target instanceof Element)) return;
  const element = viewable(event.target);
  if (element === null) return;
  if (viewImageFrom(element)) event.preventDefault();
}

async function pictureBlob(src: string): Promise<Blob> {
  const answer = await fetch(src);
  if (!answer.ok) throw new Error(`the picture didn't load (${answer.status})`);
  return answer.blob();
}

const EXTENSIONS: Record<string, string> = { "image/png": "png", "image/jpeg": "jpg", "image/webp": "webp", "image/gif": "gif", "image/avif": "avif", "image/svg+xml": "svg" };

/** A picture's file name: its words (without a kind of their own), else "Picture", and its kind. */
export function pictureName(name: string, type: string, src = ""): string {
  const words = name.replace(/\.(?:png|jpe?g|webp|gif|avif|bmp|svg)$/i, "").replace(/[^\w -]+/g, "").trim().slice(0, 80).trim();
  return `${words || "Picture"}.${EXTENSIONS[type] ?? IMAGE_FILE.exec(src.split("?")[0]!)?.[0].slice(1).toLowerCase() ?? "png"}`;
}

export const copyPicture = (src: string): void => copyImage(pictureBlob(src).then(pngOf));

export const savePicture = (src: string, name: string): void =>
  void pictureBlob(src)
    .then((blob) => saveFile(pictureName(name, blob.type, src), blob))
    .catch((error: unknown) => useEditor.getState().toastError(error, "save the image"));

/** What a right click on a picture offers. */
export const pictureItems = (src: string, name: string): MenuItem[] => [
  { label: "Copy image", icon: <Copy size={14} />, onSelect: () => copyPicture(src) },
  { label: "Save image", icon: <ImageDown size={14} />, onSelect: () => savePicture(src, name) },
];

/** A name worth showing: words, not "Picture", a file's id or a long hex. */
const named = (name: string): boolean => {
  const words = name.trim().replace(/\.(?:png|jpe?g|webp|gif|avif|bmp|svg)$/i, "");
  return words.length > 0 && !/^(?:picture|image|frames?|screenshot|img[_ -]?\d*)$/i.test(words) && !/^[\da-f-]{8,}$/i.test(words) && !/^(?=(?:.*\d){2})[a-z\d]{6,}$/i.test(words);
};

/** Mounted once (App): the listener and the viewer. */
export function ImageViewer() {
  const { images, at, open } = useViewer();
  useEffect(() => {
    document.addEventListener("click", onImageClick);
    return () => document.removeEventListener("click", onImageClick);
  }, []);
  return createPortal(<AnimatePresence>{open && images.length > 0 && <Lightbox images={images} at={at} />}</AnimatePresence>, document.body);
}

const ease = [0.2, 0, 0, 1] as const;

function Lightbox({ images, at }: { images: ViewedImage[]; at: number }) {
  const shown = images[at]!;
  const several = images.length > 1;
  const box = useRef<HTMLDivElement>(null);
  const first = useRef(shown.src);
  // How the picture showing is doing, kept by its address so a step starts at "loading".
  const [seen, setSeen] = useState<{ src: string; state: "shown" | "failed" } | null>(null);
  const state = seen?.src === shown.src ? seen.state : "loading";
  const step = (by: number) => {
    const next = at + by;
    if (next >= 0 && next < images.length) useViewer.setState({ at: next });
  };
  const stepRef = useRef(step);
  stepRef.current = step;

  // Esc closes the viewer first (over a dialog, the dialog stays); focus moves in, stays in, and goes back after.
  useEffect(() => {
    const before = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    box.current?.focus();
    const leave = escapeCloses(closeImageViewer);
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "ArrowLeft" || event.key === "ArrowRight") {
        event.preventDefault();
        event.stopPropagation();
        stepRef.current(event.key === "ArrowLeft" ? -1 : 1);
      } else if (event.key === "Tab" && box.current !== null) {
        const stops = [...box.current.querySelectorAll<HTMLElement>("button:not([disabled])")];
        if (stops.length === 0) return;
        const head = stops[0]!;
        const tail = stops[stops.length - 1]!;
        const inside = box.current.contains(document.activeElement) && document.activeElement !== box.current;
        if (event.shiftKey && (!inside || document.activeElement === head)) {
          event.preventDefault();
          tail.focus();
        } else if (!event.shiftKey && (!inside || document.activeElement === tail)) {
          event.preventDefault();
          head.focus();
        }
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => {
      leave();
      window.removeEventListener("keydown", onKey, true);
      if (before?.isConnected) before.focus({ preventScroll: true });
    };
  }, []);

  // The next and the one before, fetched ahead so a step shows at once.
  useEffect(() => {
    for (const near of [images[at + 1], images[at - 1]]) if (near) new Image().src = near.src;
  }, [images, at]);

  const label = named(shown.name) ? shown.name.trim().replace(/\.(?:png|jpe?g|webp|gif|avif|bmp|svg)$/i, "") : "";
  const stop = (event: ReactMouseEvent) => event.stopPropagation();
  return (
    <motion.div
      ref={box}
      role="dialog"
      aria-modal="true"
      aria-label={label || "Image"}
      tabIndex={-1}
      className="fixed inset-0 z-[60] flex items-center justify-center bg-black/85 outline-none backdrop-blur-[6px]"
      initial={{ opacity: 0 }}
      animate={{ opacity: 1 }}
      exit={{ opacity: 0 }}
      transition={{ duration: 0.18, ease }}
      onPointerDown={(event) => event.target === event.currentTarget && closeImageViewer()}
    >
      <div className="absolute top-3 right-3 flex items-center gap-1" onPointerDown={stop}>
        <Control label="Copy image" onClick={() => copyPicture(shown.src)} disabled={state !== "shown"}>
          <Copy size={15} />
        </Control>
        <Control label="Save image" onClick={() => savePicture(shown.src, shown.name)} disabled={state !== "shown"}>
          <Download size={15} />
        </Control>
        <Control label="Close" onClick={closeImageViewer}>
          <X size={16} />
        </Control>
      </div>

      {state === "failed" ? (
        <p className="text-[13px] text-white/60">This picture didn't load.</p>
      ) : (
        <motion.img
          key={shown.src}
          src={shown.src}
          alt={shown.name || "Image"}
          draggable={false}
          // One already here (the chat's own copy) may have loaded before its listener did.
          ref={(image) => {
            if (image?.complete && image.naturalWidth > 0 && seen?.src !== shown.src) setSeen({ src: shown.src, state: "shown" });
          }}
          onLoad={() => setSeen({ src: shown.src, state: "shown" })}
          onError={() => setSeen({ src: shown.src, state: "failed" })}
          onPointerDown={stop}
          onContextMenu={(event) => {
            event.stopPropagation();
            openMenu(event, pictureItems(shown.src, shown.name));
          }}
          // A small rise into place as it opens; a step between pictures is a quick fade, no movement.
          initial={{ opacity: 0, scale: shown.src === first.current ? 0.98 : 1 }}
          animate={{ opacity: state === "shown" ? 1 : 0, scale: 1 }}
          transition={{ duration: 0.2, ease }}
          className="max-h-[calc(100vh-112px)] max-w-[calc(100vw-32px)] rounded-lg object-contain shadow-[0_24px_80px_#000c] select-none sm:max-w-[calc(100vw-160px)]"
        />
      )}

      {state === "loading" && (
        // Only when it takes a moment (a cloud picture): nothing flashes for one already here.
        <motion.span className="pointer-events-none absolute" initial={{ opacity: 0 }} animate={{ opacity: 1 }} transition={{ delay: 0.3, duration: 0.2 }}>
          <Loader size={32} />
        </motion.span>
      )}

      {several && (
        <>
          <Arrow side="left" disabled={at === 0} onClick={() => step(-1)} />
          <Arrow side="right" disabled={at === images.length - 1} onClick={() => step(1)} />
        </>
      )}

      {(label || several) && (
        <div className="pointer-events-none absolute right-4 bottom-4 left-4 flex justify-center">
          <span className="max-w-full truncate rounded-full bg-black/50 px-3 py-1 text-[12px] text-white/70 tabular">
            {label}
            {label && several && <span className="text-white/35"> · </span>}
            {several && `${at + 1} of ${images.length}`}
          </span>
        </div>
      )}
    </motion.div>
  );
}

function Control({ label, children, ...props }: { label: string; children: ReactNode; onClick: () => void; disabled?: boolean }) {
  return (
    <button type="button" title={label} aria-label={label} {...props} className="flex size-9 items-center justify-center rounded-full text-white/70 transition-[background,color,transform] duration-150 hover:bg-white/10 hover:text-white active:scale-90 disabled:opacity-30 disabled:hover:bg-transparent">
      {children}
    </button>
  );
}

function Arrow({ side, disabled, onClick }: { side: "left" | "right"; disabled: boolean; onClick: () => void }) {
  const Icon = side === "left" ? ChevronLeft : ChevronRight;
  return (
    <button
      type="button"
      aria-label={side === "left" ? "Previous image" : "Next image"}
      title={side === "left" ? "Previous (←)" : "Next (→)"}
      disabled={disabled}
      onClick={onClick}
      onPointerDown={(event) => event.stopPropagation()}
      className={cx(
        "absolute top-1/2 flex size-10 -translate-y-1/2 items-center justify-center rounded-full bg-black/40 text-white/75 backdrop-blur transition-[background,color,opacity,transform] duration-150 hover:bg-white/15 hover:text-white active:scale-90 disabled:pointer-events-none disabled:opacity-0",
        side === "left" ? "left-2 sm:left-5" : "right-2 sm:right-5",
      )}
    >
      <Icon size={20} />
    </button>
  );
}
