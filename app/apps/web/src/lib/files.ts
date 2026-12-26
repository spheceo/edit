// What the page makes for the person to keep (a thumbnail, a frame), and where
// it ends up. In Edit's window, or a browser on the Mac running Edit, the
// server writes it into Downloads and the page says so, with Show in Finder:
// a browser download there is a copy dropped somewhere unseen (Sphe, Nov 4).
// From another device it's that device's own download.

import { api, request } from "./api";
import { selected } from "./devices";
import { copyText } from "./diagnostics";
import { useEditor } from "./store";
import { FILE_MANAGER } from "./platform";

/** Whether this page runs on the Mac that holds Edit's files (its window, or a browser there). */
export const onThisMac = (): boolean => selected === null && ["localhost", "127.0.0.1", "::1", "[::1]"].includes(location.hostname);

/** Shows a file Edit made on this Mac in Finder, saying so when it can't. */
export function showInFinder(path: string): void {
  void api.reveal(path).catch((error: unknown) => useEditor.getState().toastError(error, `show it in ${FILE_MANAGER}`));
}

/** Keeps `blob` as `name`: in this Mac's Downloads (said, with Show in Finder), or as this device's download. */
export async function saveFile(name: string, blob: Blob): Promise<void> {
  if (!onThisMac()) {
    const link = document.createElement("a");
    link.href = URL.createObjectURL(blob);
    link.download = name;
    link.click();
    setTimeout(() => URL.revokeObjectURL(link.href), 10_000);
    return;
  }
  try {
    const response = await fetch(`/api/files/save?name=${encodeURIComponent(name)}`, { method: "POST", headers: { "content-type": blob.type || "application/octet-stream" }, body: blob });
    const answer = (await response.json()) as { path?: string; error?: string };
    if (!response.ok || answer.path === undefined) throw new Error(answer.error ?? `${response.status}`);
    const path = answer.path;
    useEditor.getState().toast(`Saved to Downloads as ${path.split("/").pop()}`, "info", { label: `Show in ${FILE_MANAGER}`, run: () => showInFinder(path) });
  } catch (error) {
    useEditor.getState().toastError(error, `save ${name}`);
  }
}

/**
 * What these channels are taught (every channel's: null), with their effects and Edit's code, as one zip in this Mac's
 * Downloads for an agent outside Edit (server lessons_export.rs). It takes a minute or two, so it says it began.
 */
export async function exportLessons(channels: string[] | null, whose: string): Promise<void> {
  const { toast, toastError } = useEditor.getState();
  toast(`Exporting ${whose}'s lessons. It takes a minute or two.`);
  try {
    const made = await request<{ path: string; name: string; missing: string[] }>("POST", "/api/lessons/export", channels === null ? {} : { channels });
    const without = made.missing.length === 0 ? "" : `, without ${made.missing.length} effect${made.missing.length === 1 ? "" : "s"} whose files are gone`;
    toast(`Saved to Downloads as ${made.name}${without}`, "info", { label: `Show in ${FILE_MANAGER}`, run: () => showInFinder(made.path) });
  } catch (error) {
    toastError(error, `export ${whose}'s lessons`);
  }
}

/** `picture` as a PNG, the one kind every clipboard takes as a picture (a JPEG or WebP is drawn again). */
export async function pngOf(picture: Blob): Promise<Blob> {
  if (picture.type === "image/png") return picture;
  const bitmap = await createImageBitmap(picture);
  const canvas = document.createElement("canvas");
  canvas.width = bitmap.width;
  canvas.height = bitmap.height;
  canvas.getContext("2d")?.drawImage(bitmap, 0, 0);
  bitmap.close();
  return new Promise((resolve, reject) => canvas.toBlob((png) => (png === null ? reject(new Error("the picture couldn't be made")) : resolve(png)), "image/png"));
}

/**
 * Text that's still being made (a link the server answers with) onto the
 * clipboard: given to it as a promise inside the click, as Safari and Edit's
 * window on a Mac refuse a copy made after a wait. Answers the text and
 * whether it was copied; its own failure is thrown.
 */
export async function copyLater(text: Promise<string>): Promise<{ text: string; copied: boolean }> {
  let given: Promise<void> | null = null;
  if (typeof ClipboardItem !== "undefined" && navigator.clipboard?.write !== undefined) {
    const blob = text.then((words) => new Blob([words], { type: "text/plain" }));
    blob.catch(() => {});
    try {
      given = navigator.clipboard.write([new ClipboardItem({ "text/plain": blob })]);
      given.catch(() => {});
    } catch {
      given = null;
    }
  }
  const words = await text;
  if (given !== null) {
    try {
      await given;
      return { text: words, copied: true };
    } catch {
      // The plain way, below.
    }
  }
  return { text: words, copied: await copyText(words) };
}

/**
 * Onto the clipboard as a picture, so it pastes into Slack, Finder or a Doc.
 * `png` is handed over as a promise so the click still counts as the
 * person's: WebKit (Edit's window) and Chrome both allow that.
 */
export function copyImage(png: Promise<Blob>): void {
  const { toast, toastError } = useEditor.getState();
  if (typeof ClipboardItem === "undefined" || navigator.clipboard?.write === undefined) {
    png.catch(() => {});
    toastError(new Error("this page can't copy pictures (it needs Edit's window, or Edit's own address in a browser)"), "copy the image");
    return;
  }
  navigator.clipboard.write([new ClipboardItem({ "image/png": png })]).then(
    () => toast("Copied the image"),
    (error: unknown) => toastError(error, "copy the image"),
  );
}
