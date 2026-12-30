// Thumbnails (Nov 2 2026): the server's /api/thumbnails, for the thumbnails
// list and a thumbnail's page. A thumbnail is the team's (mamagi, through the
// relay); this Mac's server runs Claude on it and draws it.

import { machinePath, selected, type Machine } from "./devices";
import { postPicture } from "./tiles";
import type { OpenArtState, Thumbnail, ThumbRow } from "@edit/types/thumbnails";

import type { LayersChange } from "../thumbnails/layers";
import { call, confirmed } from "./teamApi";

export { working } from "./teamApi";
export type * from "@edit/types/thumbnails";

const base = (id: string) => `/api/thumbnails/${encodeURIComponent(id)}`;

export const thumbnailsApi = {
  list: () => call<{ thumbnails: ThumbRow[] }>("GET", "/api/thumbnails"),
  create: (title = "", brief = "", channel: string | null = null, machine?: Machine) => call<{ id: string }>("POST", "/api/thumbnails", { title, brief, ...(channel !== null ? { channel } : {}) }, machine),
  get: (id: string) => call<{ thumb: Thumbnail; rev: number; undone?: boolean }>("GET", base(id)),
  change: (id: string, change: { title?: string; brief?: string; }, machine?: Machine) => call<{ thumb: Thumbnail; rev: number }>("PUT", base(id), change, machine),
  remove: (id: string) => call<void>("DELETE", base(id)),
  /** A message, with the version the person is looking at (the one the turn works on). */
  chat: (id: string, text: string, images: string[], version?: string, machine?: Machine) => call<{ ok: true }>("POST", `${base(id)}/chat`, { text, images, ...(version !== undefined ? { version } : {}) }, machine).then(confirmed),
  stop: (id: string) => call<{ stopped: boolean }>("POST", `${base(id)}/stop`),
  switchVersion: (id: string, version: string) => call<{ thumb: Thumbnail; rev: number }>("POST", `${base(id)}/versions/switch`, { version }),
  /** Layers the person moved, sized, turned, retyped or took off, on the version they're looking at. */
  changeLayers: (id: string, change: LayersChange, version?: string) => call<{ thumb: Thumbnail; rev: number }>("PUT", `${base(id)}/layers`, { ...change, ...(version !== undefined ? { version } : {}) }),
  /** A comment pinned at a spot on the canvas (canvas px), on the version showing; and one taken back. */
  comment: (id: string, at: { x: number; y: number }, text: string, version?: string) => call<{ thumb: Thumbnail; rev: number }>("POST", `${base(id)}/comments`, { ...at, text, ...(version !== undefined ? { version } : {}) }),
  /** A comment's pin moved, or its words changed (only what's given). */
  editComment: (id: string, comment: string, change: { x?: number; y?: number; text?: string }) => call<{ thumb: Thumbnail; rev: number }>("PUT", `${base(id)}/comments/${encodeURIComponent(comment)}`, change),
  removeComment: (id: string, comment: string) => call<{ thumb: Thumbnail; rev: number }>("DELETE", `${base(id)}/comments/${encodeURIComponent(comment)}`),
  takeFinal: (id: string, version: string) => call<{ thumb: Thumbnail; rev: number }>("POST", `${base(id)}/versions/final`, { version }),
  /** The thumbnail's versions as they stand, put on its one review link in place of what it showed: the link. */
  share: (id: string) => call<{ url: string }>("POST", `${base(id)}/share`, {}),
  /** The team's OpenArt credits, all accounts together. */
  openart: () => call<OpenArtState>("GET", "/api/thumbnails/openart"),
};

/** Where a layer's picture is: the thumbnail's image, or the library's. */
export const sourceUrl = (id: string, source: string, machine = selected): string =>
  machinePath(source.startsWith("asset:") ? `/api/thumbnails/assets/${encodeURIComponent(source.slice(6))}/file` : `${base(id)}/images/${encodeURIComponent(source)}`, machine);

/** A picture put with a thumbnail: its image's id. */
export async function addPicture(id: string, file: File, progress: (loaded: number) => void, signal: AbortSignal, machine = selected): Promise<string> {
  const image = await postPicture(`${base(id)}/images`, file, progress, signal, (imageId) => sourceUrl(id, imageId, machine), machine);
  return image.id;
}

export const renderUrl = (id: string, at: number | null | undefined): string => machinePath(`${base(id)}/render?at=${at ?? 0}`);
