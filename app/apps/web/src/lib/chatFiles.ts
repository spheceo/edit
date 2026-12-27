// Files attached to the next message in a chat on the right (Sphe, Nov 3:
// "the changes we've made to ui and files functionality on the composer must
// apply to ALL chat's"): + beside the model opens Finder, a file dropped on
// the composer or pasted into it is attached. An attached file stays on this
// device, held in this page's memory alone, until Send: nothing is uploaded,
// imported or read by any Edit before that, and taking it off (or closing the
// page, which asks first: `holdingFiles`) leaves nothing behind. Once sent, the
// message's delivery (sentNow.ts) puts its files up by the chat's own uploader
// (`landFiles`: the editor's into the project, a thumbnail's into its images,
// an idea's beside its pictures), then sends the words. What has landed is
// remembered on the file, so a retry never uploads it twice. What the server
// would refuse is refused as it's attached. Kept per chat (`key`), so a chat's
// files never ride along with another's.

import { machinePath, selected, type Machine } from "./devices";
import { create } from "zustand";

export type FileKind = "image" | "video" | "audio" | "file";

export interface ChatFile {
  id: number;
  name: string;
  size: number;
  kind: FileKind;
  /** A picture's own pixels (an object URL, let go with the file), or where it already is. */
  preview: string | null;
  /** The file on this device, until it has landed. */
  file?: File;
  /** "done": the chat has it (`landed`). "failed": it couldn't go (`error`); the next send tries it again. */
  state: "held" | "done" | "failed";
  error?: string;
  /** What the upload made (the chat's own: a media id, an image id, a stored picture). */
  landed?: unknown;
}

/** Uploads one file, saying how much is sent; answers what it became. */
export type Uploader = (file: File, progress: (loaded: number) => void, signal: AbortSignal) => Promise<unknown>;

/** Why a chat won't take this file (thumbnails and ideas take pictures), or null. */
export type Accept = (file: File) => string | null;

/** What a chat refuses as it's attached, as its server would: a file, and more than a message carries (`words` say so). */
export interface Rules {
  accept?: Accept;
  most?: { count: number; words: string };
}

/** How a chat's files go up once their message is sent, and what it takes. */
export interface ChatUploads extends Rules {
  upload: Uploader;
}

interface State {
  chats: Record<string, ChatFile[]>;
}

export const useChatFiles = create<State>(() => ({ chats: {} }));

const NONE: ChatFile[] = [];

/** A chat's attached files. */
export function useFilesOf(key: string): ChatFile[] {
  return useChatFiles((state) => state.chats[key] ?? NONE);
}

let next = 0;

/** An upload returned from a queue stays attached without having to upload again. */
export function uploadedFile(file: Pick<ChatFile, "name" | "kind" | "size" | "landed">): ChatFile {
  return { ...file, id: ++next, preview: null, state: "done" };
}

/** Every file whose message hasn't gone: on a composer, queued, on its way, or on a message that failed. */
const held = new Set<ChatFile>();
/** The deliveries putting files up now. */
const landings = new Set<AbortController>();

/** Whether leaving the page would lose files (store.ts asks first; update.ts's own reload waits). */
export const holdingFiles = (): boolean => held.size > 0;

/** Their message went: leaving loses nothing of them now. */
export function sentFiles(files: readonly ChatFile[]): void {
  for (const one of files) held.delete(one);
}

/** Done with for good (taken off, their message gone or shown by the chat itself): the file and its preview are let go. */
export function letGo(files: readonly ChatFile[]): void {
  for (const one of files) {
    held.delete(one);
    one.file = undefined;
    if (one.preview?.startsWith("blob:")) URL.revokeObjectURL(one.preview);
  }
}

/** Another account signed in: nothing the last one attached stays, or goes on uploading. */
export function discardFiles(): void {
  for (const stop of landings) stop.abort();
  letGo([...held]);
  useChatFiles.setState({ chats: {} });
}

export function kindOf(file: { type: string; name: string }): FileKind {
  if (file.type.startsWith("image/") || /\.(heic|heif|avif|psd|tiff?)$/iu.test(file.name)) return "image";
  if (file.type.startsWith("video/")) return "video";
  if (file.type.startsWith("audio/")) return "audio";
  return "file";
}

/** Pictures a browser draws itself get a preview; anything else (HEIC, PSD) shows its icon. */
const DRAWN = /^image\/(png|jpe?g|gif|webp|avif|bmp|svg\+xml)$/u;

/**
 * Attaches `given` (files picked, or what a drop or a paste carries) to
 * `key`'s next message: held here, nothing sent. Answers the refusals' words, to
 * show as a notice, not an error: an error's words go in the server's log.
 */
export function attachFiles(key: string, given: readonly File[] | DataTransfer, { accept, most }: Rules = {}): string[] {
  const files = "items" in given ? [...given.files] : given;
  // A folder comes as a file that can't be read: told apart while the drop is still being handled.
  const entries = "items" in given ? [...given.items].map((item) => item.webkitGetAsEntry?.()) : [];
  const folders = entries.flatMap((entry) => (entry?.isDirectory ? [entry.name] : []));
  const all = useChatFiles.getState().chats[key] ?? NONE;
  // One that couldn't go, attached again, takes its place.
  const replaced = all.filter((one) => one.state === "failed" && files.some((file) => file.name === one.name));
  const had = all.filter((one) => !replaced.includes(one));
  // The same file already on this message (a paste heard twice, the page's
  // listener and the composer's) is attached once.
  const signature = (one: { name: string; size: number }) => `${one.name}\n${one.size}`;
  const present = new Set(had.map(signature));
  const refused: string[] = [];
  const over: string[] = [];
  const taken: ChatFile[] = [];
  for (const file of files) {
    if (file.name === "" || present.has(signature(file))) continue;
    present.add(signature(file));
    const no = folders.includes(file.name)
      ? "folders can't be attached"
      : file.name.startsWith(".")
        ? "hidden files can't be attached"
        : file.size === 0
          ? "it's empty"
          : (accept?.(file) ?? null);
    if (no !== null) refused.push(`${file.name}: ${no}`);
    else if (most !== undefined && had.length + taken.length >= most.count) over.push(file.name);
    else taken.push({ id: ++next, name: file.name, size: file.size, kind: kindOf(file), preview: DRAWN.test(file.type) ? URL.createObjectURL(file) : null, file, state: "held" });
  }
  if (over.length > 0) refused.push(`${most!.words} Left out: ${over.join(", ")}.`);
  if (taken.length > 0 || replaced.length > 0) {
    letGo(replaced);
    for (const one of taken) held.add(one);
    useChatFiles.setState(({ chats }) => ({ chats: { ...chats, [key]: [...had, ...taken] } }));
  }
  return refused;
}

/** Takes one off the message: gone, with nothing sent (one an earlier try already put up stays where it went). */
export function detachFile(key: string, id: number): void {
  const list = useChatFiles.getState().chats[key] ?? NONE;
  letGo(list.filter((one) => one.id === id));
  useChatFiles.setState(({ chats }) => ({ chats: { ...chats, [key]: list.filter((one) => one.id !== id) } }));
}

/** The composer's files, taken off it for a message. */
export function takeFiles(key: string): ChatFile[] {
  const list = useChatFiles.getState().chats[key] ?? NONE;
  if (list.length > 0) useChatFiles.setState(({ chats }) => ({ chats: { ...chats, [key]: [] } }));
  return list;
}

/** Files taken for a message that didn't go: back on the composer, ahead of any attached since. */
export function restoreFiles(key: string, files: ChatFile[]): void {
  if (files.length === 0) return;
  useChatFiles.setState(({ chats }) => {
    const had = chats[key] ?? [];
    return { chats: { ...chats, [key]: [...files.filter((one) => !had.some((each) => each.id === one.id)), ...had] } };
  });
}

/** Still to go up: the rest are where the chat can read them (a file taken back off the server's queue has nothing here to send). */
export const toLand = (files: readonly ChatFile[]): ChatFile[] => files.filter((one) => one.state !== "done");

/** A held file is only a way to read it: moved, changed or on a drive taken out since, it can't be. */
const readable = (file: File): Promise<boolean> =>
  file.slice(0, 1).arrayBuffer().then(
    () => true,
    () => false,
  );

/** Files going up now, so one whose send was just cancelled is out of the way before it's sent again. */
const landing = new WeakMap<ChatFile, Promise<void>>();

async function landOne(one: ChatFile, upload: Uploader, progress: (loaded: number) => void, signal: AbortSignal): Promise<void> {
  const { file } = one;
  const lost = () => new Error(`Attach ${one.name} again: it can't be read any more.`);
  try {
    if (file === undefined || !(await readable(file))) throw lost();
    signal.throwIfAborted();
    const landed = await upload(file, progress, signal).catch(async (error: unknown) => {
      signal.throwIfAborted();
      // Gone part way: its upload fails as a lost connection does.
      throw (await readable(file)) ? error : lost();
    });
    one.landed = landed;
    one.state = "done";
    one.error = undefined;
    one.file = undefined;
  } catch (error) {
    if (!signal.aborted) {
      one.state = "failed";
      one.error = error instanceof Error ? error.message : String(error);
    }
    throw error;
  }
}

/**
 * Puts up what hasn't landed, two at a time, each remembered on its file. One
 * that fails doesn't stop the rest: once they're through, its error is thrown,
 * and the next try has only it left. `signal` stops them all.
 */
export async function landFiles(files: readonly ChatFile[], upload: Uploader, signal: AbortSignal, progress: (loaded: number, total: number) => void = () => {}): Promise<void> {
  signal.throwIfAborted();
  const queue = toLand(files);
  if (queue.length === 0) return;
  const stop = new AbortController();
  const abort = () => stop.abort(signal.reason);
  signal.addEventListener("abort", abort, { once: true });
  landings.add(stop);
  const total = queue.reduce((sum, one) => sum + one.size, 0);
  const loaded = new Map<ChatFile, number>();
  const failures: unknown[] = [];
  const worker = async () => {
    for (let one = queue.shift(); one !== undefined && !stop.signal.aborted; one = queue.shift()) {
      const item = one;
      await landing.get(item)?.catch(() => {});
      if (item.state === "done" || stop.signal.aborted) continue;
      const say = (sent: number) => {
        loaded.set(item, Math.min(sent, item.size));
        progress([...loaded.values()].reduce((sum, each) => sum + each, 0), total);
      };
      const run = landOne(item, upload, say, stop.signal);
      landing.set(item, run);
      await run.then(() => say(item.size), (error: unknown) => failures.push(error));
    }
  };
  try {
    progress(0, total);
    await Promise.all([worker(), worker()]);
  } finally {
    signal.removeEventListener("abort", abort);
    landings.delete(stop);
  }
  stop.signal.throwIfAborted();
  if (failures.length > 0) throw failures[0];
}

const megabytes = (count: number) => count * 1024 * 1024;

/** Pictures of these types, up to this size: what an idea's or a thumbnail's server takes, in its words. */
const picturesOf = (types: readonly string[], words: string, most: number): Accept => (file) =>
  !types.includes(file.type) ? words : file.size > megabytes(most) ? `A picture is at most ${most} MB.` : null;

/** What each chat's server takes with one message (a script's: footage, script/api.ts). */
export const PROJECT_FILES: Rules = { most: { count: 20, words: "At most 20 files with one message." } };
const EIGHT = { count: 8, words: "Eight pictures at most with one message." };
export const IDEA_FILES: Rules = { accept: picturesOf(["image/jpeg", "image/png", "image/webp", "image/gif"], "Add a JPEG, PNG, WebP or GIF picture.", 15), most: EIGHT };
export const THUMBNAIL_FILES: Rules = { accept: picturesOf(["image/jpeg", "image/png", "image/webp"], "Add a JPEG, PNG or WebP picture.", 20), most: EIGHT };

/** An upload by XHR (fetch can't say how much is sent), its JSON answer back. */
export function postFile(
  url: string, file: Blob, progress: (loaded: number) => void, signal: AbortSignal,
  headers: Record<string, string> = {}, machine: Machine = selected, method: "POST" | "PUT" = "POST",
): Promise<unknown> {
  return new Promise((resolve, reject) => {
    const xhr = new XMLHttpRequest();
    signal.throwIfAborted();
    xhr.open(method, machinePath(url, machine));
    const abort = () => xhr.abort();
    xhr.onloadend = () => signal.removeEventListener("abort", abort);
    if (method === "PUT") xhr.timeout = 5 * 60_000;
    for (const [name, value] of Object.entries(headers)) xhr.setRequestHeader(name, value);
    xhr.upload.onprogress = (event) => progress(event.loaded);
    xhr.upload.onload = () => progress(file.size);
    xhr.onload = () => {
      let body: unknown = null;
      try {
        body = JSON.parse(xhr.responseText);
      } catch {
        body = { error: xhr.responseText };
      }
      if (xhr.status >= 200 && xhr.status < 300) resolve(body);
      else {
        const message = xhr.status === 413 ? "That file is too large to send." : (body as { error?: string } | null)?.error;
        reject(new UploadError(message || `The upload failed (${xhr.status}).`, xhr.status));
      }
    };
    xhr.onerror = xhr.ontimeout = () => reject(new UploadError("Connection lost.", 0));
    xhr.onabort = () => reject(new Error("cancelled"));
    signal.addEventListener("abort", abort, { once: true });
    xhr.send(file);
  });
}

export class UploadError extends Error {
  constructor(message: string, readonly status: number) {
    super(message);
  }
}
