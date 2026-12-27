// The small pictures above a chat's message. The full one is megabytes, and on the website it comes
// up the computer's own connection, so a tile never waits for it:
// - one just sent is shrunk here as it uploads and kept for this tab (through the full navigation
//   that opens new work on another computer), so its tile is there at once;
// - any other thumbnail picture is asked for small (`?small`, routes/thumbnails.rs; a computer whose
//   Edit is older sends it whole).
// The image viewer still opens the picture itself.

import { postFile } from "./chatFiles";
import type { Machine } from "./devices";

/** Upload once while making the tile. Keep it under the same machine and URL as the landed image. */
export async function postPicture<T extends { id: string } = { id: string }>(
  path: string, file: File, progress: (loaded: number) => void, signal: AbortSignal, source: (id: string) => string, machine?: Machine,
): Promise<T> {
  const tile = shrink(file);
  const url = `${path}?name=${encodeURIComponent(file.name || "reference.png")}`;
  const reply = await postFile(url, file, progress, signal, { "content-type": file.type }, machine) as { image?: T } | null;
  const image = reply?.image;
  if (!image?.id) throw new Error("Edit didn't confirm the picture upload. Try again.");
  await keepTile(source(image.id), tile);
  return image;
}

const KEY = "edit.tile.";
/** A tile is 96 px high (ChatComposer.tsx SentFiles), on a screen of two pixels to one. */
const HEIGHT = 192;

/** Keeps a tile (`shrink`'s) for the picture at `src`. One the browser couldn't draw, or a full store, only means it's downloaded. */
export async function keepTile(src: string, tile: Promise<string | null>): Promise<void> {
  const data = await tile;
  if (data === null) return;
  try {
    sessionStorage.setItem(KEY + src, data);
  } catch {}
}

/** `file` at a tile's size, as an address an <img> takes. */
export async function shrink(file: Blob): Promise<string | null> {
  try {
    const picture = await createImageBitmap(file, { resizeHeight: HEIGHT, resizeQuality: "high" });
    const canvas = document.createElement("canvas");
    canvas.width = picture.width;
    canvas.height = picture.height;
    canvas.getContext("2d")!.drawImage(picture, 0, 0);
    picture.close();
    return canvas.toDataURL("image/webp", 0.85);
  } catch {
    return null;
  }
}

/** What a chat's tile shows for the picture at `src`. */
export function tileOf(src: string): string {
  return sessionStorage.getItem(KEY + src) ?? (/\/api\/thumbnails\/[^/?]+\/images\/[^/?]+$/u.test(src) ? src + "?small" : src);
}
