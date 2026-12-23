import { afterEach, describe, expect, it, vi } from "vitest";

import { attachFiles, detachFile, discardFiles, holdingFiles, IDEA_FILES, landFiles, PROJECT_FILES, restoreFiles, takeFiles, THUMBNAIL_FILES, useChatFiles } from "./chatFiles";

const picture = (name: string, type = "image/png") => new File([new Uint8Array(10)], name, { type });
const sized = (file: File, size: number) => Object.defineProperty(file, "size", { value: size });
const names = (chat: string) => (useChatFiles.getState().chats[chat] ?? []).map((one) => one.name);
const signal = () => new AbortController().signal;

afterEach(() => {
  discardFiles();
  vi.restoreAllMocks();
});

describe("files attached in a chat", () => {
  it("are held here, each chat's its own, until its message takes them", () => {
    expect(attachFiles("one", [picture("a.png")])).toEqual([]);
    expect(holdingFiles()).toBe(true);
    expect(takeFiles("two")).toEqual([]);
    expect(takeFiles("one")).toMatchObject([{ name: "a.png", state: "held" }]);
    expect(names("one")).toEqual([]);
    // On its message now: still only here.
    expect(holdingFiles()).toBe(true);
  });

  it("attaches the same file once when a paste is heard twice", () => {
    attachFiles("twice", [picture("a.png")]);
    attachFiles("twice", [picture("a.png")]);
    expect(names("twice")).toEqual(["a.png"]);
  });

  it("lets go of one taken off, its preview with it", () => {
    const revoke = vi.spyOn(URL, "revokeObjectURL");
    attachFiles("off", [picture("a.png")]);
    const [one] = useChatFiles.getState().chats.off!;
    detachFile("off", one!.id);
    expect(names("off")).toEqual([]);
    expect(revoke).toHaveBeenCalledWith(one!.preview);
    expect(one!.file).toBeUndefined();
    expect(holdingFiles()).toBe(false);
  });

  it("refuses what each server would, in its words", () => {
    const text = new File(["x"], "notes.txt", { type: "text/plain" });
    const gif = () => picture("a.gif", "image/gif");
    expect(attachFiles("idea", [text, gif(), sized(picture("big.png"), 15 * 1024 * 1024 + 1)], IDEA_FILES)).toEqual(["notes.txt: Add a JPEG, PNG, WebP or GIF picture.", "big.png: A picture is at most 15 MB."]);
    expect(names("idea")).toEqual(["a.gif"]);
    expect(attachFiles("thumb", [gif(), sized(picture("fine.png"), 20 * 1024 * 1024), sized(picture("big.png"), 20 * 1024 * 1024 + 1)], THUMBNAIL_FILES)).toEqual([
      "a.gif: Add a JPEG, PNG or WebP picture.",
      "big.png: A picture is at most 20 MB.",
    ]);
    expect(names("thumb")).toEqual(["fine.png"]);
  });

  it("says which are more than a message carries", () => {
    const many = (count: number, from = 0) => Array.from({ length: count }, (_, index) => picture(`${index + from}.png`));
    expect(attachFiles("thumb", many(7), THUMBNAIL_FILES)).toEqual([]);
    expect(attachFiles("thumb", many(3, 7), THUMBNAIL_FILES)).toEqual(["Eight pictures at most with one message. Left out: 8.png, 9.png."]);
    expect(names("thumb")).toHaveLength(8);
    expect(attachFiles("project", many(21), PROJECT_FILES)).toEqual(["At most 20 files with one message. Left out: 20.png."]);
  });

  it("refuses a dropped folder, a hidden file and an empty one, and takes the rest of the drop", () => {
    const files = [picture("case"), picture(".DS_Store"), new File([], "none.mp4"), picture("a.png")];
    const items = files.map((file) => ({ kind: "file", webkitGetAsEntry: () => ({ name: file.name, isDirectory: file.name === "case" }) }));
    expect(attachFiles("drop", { files, items } as unknown as DataTransfer)).toEqual(["case: folders can't be attached", ".DS_Store: hidden files can't be attached", "none.mp4: it's empty"]);
    expect(names("drop")).toEqual(["a.png"]);
  });
});

describe("a message's files going up", () => {
  it("lands each once: one that fails leaves the rest up, and the next try sends it alone", async () => {
    attachFiles("t", [picture("a.png"), picture("b.png"), picture("c.png")]);
    const files = takeFiles("t");
    const sent: string[] = [];
    let fail = "b.png";
    const upload = async (file: File, progress: (loaded: number) => void) => {
      sent.push(file.name);
      progress(5);
      if (file.name === fail) throw new Error("Connection lost.");
      return `id-${file.name}`;
    };
    await expect(landFiles(files, upload, signal())).rejects.toThrow("Connection lost.");
    expect(sent).toEqual(["a.png", "b.png", "c.png"]);
    expect(files.map((one) => [one.state, one.landed ?? one.error])).toEqual([["done", "id-a.png"], ["failed", "Connection lost."], ["done", "id-c.png"]]);
    fail = "";
    const said: number[] = [];
    await landFiles(files, upload, signal(), (loaded, total) => said.push(loaded / total));
    expect(sent.slice(3)).toEqual(["b.png"]);
    expect(said).toEqual([0, 0.5, 1]);
    expect(files.map((one) => one.landed)).toEqual(["id-a.png", "id-b.png", "id-c.png"]);
  });

  it("passes over one already there with no file here (taken back off the server's queue)", async () => {
    const upload = vi.fn();
    await landFiles([{ id: -1, name: "clip.mp4", size: 0, kind: "video", preview: null, state: "done", landed: { media: "m1" } }], upload, signal());
    expect(upload).not.toHaveBeenCalled();
  });

  it("asks for one that can't be read any more to be attached again, which takes its place", async () => {
    const moved = picture("clip.png");
    attachFiles("t", [moved]);
    moved.slice = () => ({ arrayBuffer: () => Promise.reject(new DOMException("gone", "NotReadableError")) }) as unknown as Blob;
    const files = takeFiles("t");
    const upload = vi.fn();
    await expect(landFiles(files, upload, signal())).rejects.toThrow("Attach clip.png again: it can't be read any more.");
    expect(upload).not.toHaveBeenCalled();
    restoreFiles("t", files);
    expect(useChatFiles.getState().chats.t![0]).toMatchObject({ state: "failed" });
    attachFiles("t", [picture("clip.png")]);
    expect(useChatFiles.getState().chats.t!.map((one) => [one.name, one.state])).toEqual([["clip.png", "held"]]);
  });

  it("sends one again only once its cancelled upload is out of the way", async () => {
    attachFiles("t", [picture("a.png")]);
    const files = takeFiles("t");
    const going: { reject: (error: Error) => void; resolve: (id: string) => void }[] = [];
    const upload = () => new Promise((resolve, reject) => going.push({ resolve, reject }));
    const stop = new AbortController();
    const first = landFiles(files, upload, stop.signal);
    await vi.waitFor(() => expect(going).toHaveLength(1));
    stop.abort();
    const second = landFiles(files, upload, signal());
    await new Promise((done) => setTimeout(done, 5));
    expect(going).toHaveLength(1);
    going[0]!.reject(new Error("cancelled"));
    await expect(first).rejects.toThrow();
    await vi.waitFor(() => expect(going).toHaveLength(2));
    going[1]!.resolve("id");
    await second;
    expect(files[0]).toMatchObject({ state: "done", landed: "id" });
  });

  it("another account signing in stops them and leaves nothing to send", async () => {
    attachFiles("t", [picture("a.png")]);
    attachFiles("other", [picture("b.png")]);
    const files = takeFiles("t");
    let aborted = false;
    const upload = (_file: File, _progress: unknown, given: AbortSignal) =>
      new Promise((_, reject) => given.addEventListener("abort", () => ((aborted = true), reject(new Error("cancelled")))));
    const landing = landFiles(files, upload, signal());
    const failed = expect(landing).rejects.toThrow();
    await new Promise((done) => setTimeout(done, 5));
    discardFiles();
    await failed;
    expect(aborted).toBe(true);
    expect(holdingFiles()).toBe(false);
    expect(names("other")).toEqual([]);
    const again = vi.fn();
    await expect(landFiles(files, again, signal())).rejects.toThrow("Attach a.png again");
    expect(again).not.toHaveBeenCalled();
  });
});
