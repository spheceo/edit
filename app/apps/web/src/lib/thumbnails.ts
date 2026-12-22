// Thumbnails (Nov 2 2026): the server's /api/thumbnails, for the thumbnails
// list and a thumbnail's page. A thumbnail is the team's (mamagi, through the
// relay); this Mac's server runs Claude on it and draws it.

import { postFile } from "./chatFiles";
import { machineFetch, machinePath, selected, type Machine } from "./devices";
import { keepTile, shrink } from "./tiles";
import type { OpenArtState, Thumbnail, ThumbRow } from "@edit/types/thumbnails";

export type * from "@edit/types/thumbnails";

async function call<T>(method: string, path: string, body?: unknown, machine?: Machine): Promise<T> {
  const response = await machineFetch(path, {
    method,
    ...(body === undefined ? {} : { headers: { "content-type": "application/json" }, body: JSON.stringify(body) }),
  }, machine);
  if (response.status === 204) return undefined as T;
  const text = await response.text();
  let parsed: unknown = null;
  try {
    parsed = text === "" ? null : JSON.parse(text);
  } catch {
    parsed = null;
  }
  if (!response.ok) {
    const said = parsed !== null && typeof parsed === "object" && typeof (parsed as { error?: unknown }).error === "string" ? (parsed as { error: string }).error : text || `${response.status}`;
    throw new Error(said);
  }
  return parsed as T;
}

const base = (id: string) => `/api/thumbnails/${encodeURIComponent(id)}`;

export const thumbnailsApi = {
  list: () => call<{ thumbnails: ThumbRow[] }>("GET", "/api/thumbnails"),
  create: (title = "", brief = "", channel: string | null = null, machine?: Machine) => call<{ id: string }>("POST", "/api/thumbnails", { title, brief, ...(channel !== null ? { channel } : {}) }, machine),
  get: (id: string) => call<{ thumb: Thumbnail; rev: number; undone?: boolean }>("GET", base(id)),
  change: (id: string, change: { title?: string; brief?: string; quality?: { layers: string[]; value: number } }, machine?: Machine) => call<{ thumb: Thumbnail; rev: number }>("PUT", base(id), change, machine),
  remove: (id: string) => call<void>("DELETE", base(id)),
  /** A message, with the version the person is looking at (the one the turn works on). */
  chat: (id: string, text: string, images: string[], version?: string, machine?: Machine) => call<{ ok: true }>("POST", `${base(id)}/chat`, { text, images, ...(version !== undefined ? { version } : {}) }, machine),
  stop: (id: string) => call<{ stopped: boolean }>("POST", `${base(id)}/stop`),
  switchVersion: (id: string, version: string) => call<{ thumb: Thumbnail; rev: number }>("POST", `${base(id)}/versions/switch`, { version }),
  /** A comment pinned at a spot on the canvas (canvas px), on the version showing; and one taken back. */
  comment: (id: string, at: { x: number; y: number }, text: string, version?: string) => call<{ thumb: Thumbnail; rev: number }>("POST", `${base(id)}/comments`, { ...at, text, ...(version !== undefined ? { version } : {}) }),
  /** A comment's pin moved, or its words changed (only what's given). */
  editComment: (id: string, comment: string, change: { x?: number; y?: number; text?: string }) => call<{ thumb: Thumbnail; rev: number }>("PUT", `${base(id)}/comments/${encodeURIComponent(comment)}`, change),
  removeComment: (id: string, comment: string) => call<{ thumb: Thumbnail; rev: number }>("DELETE", `${base(id)}/comments/${encodeURIComponent(comment)}`),
  takeFinal: (id: string, version: string) => call<{ thumb: Thumbnail; rev: number }>("POST", `${base(id)}/versions/final`, { version }),
  /** The version being looked at, put on the thumbnail's review link: the link. */
  share: (id: string, version?: string) => call<{ url: string }>("POST", `${base(id)}/share`, version !== undefined ? { version } : {}),
  /** The team's OpenArt credits, all accounts together. */
  openart: () => call<OpenArtState>("GET", "/api/thumbnails/openart"),
};

/** Where a layer's picture is: the thumbnail's image, or the library's. */
export const sourceUrl = (id: string, source: string, machine = selected): string =>
  machinePath(source.startsWith("asset:") ? `/api/thumbnails/assets/${encodeURIComponent(source.slice(6))}/file` : `${base(id)}/images/${encodeURIComponent(source)}`, machine);

/** A picture put with a thumbnail: its image's id. */
export async function addPicture(id: string, file: File, progress: (loaded: number) => void, signal: AbortSignal, machine = selected): Promise<string> {
  const tile = shrink(file);
  const { image } = (await postFile(`${base(id)}/images?name=${encodeURIComponent(file.name || "reference.png")}`, file, progress, signal, { "content-type": file.type }, machine)) as { image: { id: string } };
  await keepTile(sourceUrl(id, image.id, machine), tile);
  return image.id;
}

export const renderUrl = (id: string, at: number | null | undefined): string => machinePath(`${base(id)}/render?at=${at ?? 0}`);

export const working = (thumb: Thumbnail): boolean => thumb.run !== null && (thumb.run.state === "running" || thumb.run.state === "queued");
