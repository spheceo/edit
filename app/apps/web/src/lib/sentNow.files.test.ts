// A message's files go up as it's sent (chatFiles.ts), before its words: stopped, tried again and kept in order here.
import { afterEach, describe, expect, it, vi } from "vitest";

import { attachFiles, discardFiles, holdingFiles, takeFiles } from "./chatFiles";
import { cancelSent, editSent, pendingOf, retrySent, sending, sendNow, settleSent, takeReturned } from "./sentNow";

const clip = (name: string) => new File([new Uint8Array(100)], name, { type: "video/mp4" });
function attached(chat: string, ...files: string[]) {
  attachFiles(chat, files.map(clip));
  return takeFiles(chat);
}

/** An uploader answered by hand. */
function uploads() {
  const going: { name: string; progress: (loaded: number) => void; land: () => void; fail: (why: string) => void; aborted: boolean }[] = [];
  const upload = (file: File, progress: (loaded: number) => void, signal: AbortSignal) =>
    new Promise((resolve, reject) => {
      const one = { name: file.name, progress, land: () => resolve(`id-${file.name}`), fail: (why: string) => reject(new Error(why)), aborted: false };
      signal.addEventListener("abort", () => ((one.aborted = true), reject(new Error("cancelled"))));
      going.push(one);
    });
  return { going, upload, on: (count: number) => vi.waitFor(() => expect(going).toHaveLength(count)) };
}

let chat = "";
let made = 0;
const fresh = () => (chat = `chat-${++made}`);
afterEach(() => discardFiles());

describe("a message sent with files", () => {
  it("puts them up, saying how far, then sends the words, and only then counts as with the agent", async () => {
    fresh();
    const { going, upload, on } = uploads();
    const deliver = vi.fn(async () => {});
    const files = attached(chat, "a.mp4", "b.mp4");
    sendNow(chat, [], { text: "Use these", files, upload, deliver });
    await on(2);
    going[0]!.progress(50);
    expect(pendingOf(chat)[0]!.landing).toEqual({ loaded: 50, total: 200 });
    expect(sending(chat, [])).toBe(false);
    // Whatever the chat gets meanwhile isn't this one.
    settleSent(chat, [{ id: "u", kind: "user", text: "Use these", at: 5 }]);
    expect(pendingOf(chat)).toHaveLength(1);
    going[0]!.land();
    going[1]!.land();
    await vi.waitFor(() => expect(pendingOf(chat)[0]!.state).toBe("sent"));
    expect(deliver).toHaveBeenCalledOnce();
    expect(files.map((one) => one.landed)).toEqual(["id-a.mp4", "id-b.mp4"]);
    expect(sending(chat, [])).toBe(true);
    expect(holdingFiles()).toBe(false);
  });

  it("Cancel stops the upload, sends nothing, and gives the words, files and quotes back; sent again, what landed isn't uploaded twice", async () => {
    fresh();
    const { going, upload, on } = uploads();
    const deliver = vi.fn(async () => {});
    const files = attached(chat, "a.mp4", "b.mp4");
    const quotes = [{ id: 1, from: "title 2", text: "Cops" }];
    const { id } = sendNow(chat, [], { text: "Use these", files, quotes, upload, deliver });
    await on(2);
    going[0]!.land();
    await vi.waitFor(() => expect(files[0]!.state).toBe("done"));
    editSent(id);
    expect(going[1]!.aborted).toBe(true);
    await vi.waitFor(() => expect(pendingOf(chat)).toEqual([]));
    expect(deliver).not.toHaveBeenCalled();
    const [back] = takeReturned(chat);
    expect(back).toMatchObject({ words: "Use these", quotes });
    expect(back!.files).toEqual(files);
    expect(holdingFiles()).toBe(true);
    sendNow(chat, [], { text: "Use these", files: back!.files, upload, deliver });
    await on(3);
    expect(going[2]!.name).toBe("b.mp4");
    going[2]!.land();
    await vi.waitFor(() => expect(deliver).toHaveBeenCalledOnce());
  });

  it("× on it stops the upload and lets its files go", async () => {
    fresh();
    const { going, upload, on } = uploads();
    const deliver = vi.fn(async () => {});
    const { id } = sendNow(chat, [], { text: "Use this", files: attached(chat, "a.mp4"), upload, deliver });
    await on(1);
    cancelSent(id);
    expect(going[0]!.aborted).toBe(true);
    await vi.waitFor(() => expect(pendingOf(chat)).toEqual([]));
    expect([deliver.mock.calls.length, takeReturned(chat).length, holdingFiles()]).toEqual([0, 0, false]);
  });

  it("Retry goes on from what landed, with the same id: after a failed upload, and after a send that didn't go", async () => {
    fresh();
    const { going, upload, on } = uploads();
    const ids: string[] = [];
    let refuse = true;
    const deliver = async (id: string) => {
      ids.push(id);
      if (refuse) throw new Error("the agent is still working");
    };
    const { id } = sendNow(chat, [], { text: "Use these", files: attached(chat, "a.mp4", "b.mp4"), upload, deliver });
    await on(2);
    going[0]!.land();
    going[1]!.fail("Connection lost.");
    await vi.waitFor(() => expect(pendingOf(chat)[0]).toMatchObject({ state: "failed", failure: "Connection lost.", landing: undefined }));
    expect(ids).toEqual([]);
    retrySent(id);
    await on(3);
    expect(going[2]!.name).toBe("b.mp4");
    going[2]!.land();
    await vi.waitFor(() => expect(pendingOf(chat)[0]).toMatchObject({ state: "failed", failure: "the agent is still working" }));
    expect(holdingFiles()).toBe(true);
    refuse = false;
    retrySent(id);
    await vi.waitFor(() => expect(pendingOf(chat)[0]!.state).toBe("sent"));
    expect(going).toHaveLength(3);
    expect(ids).toEqual([id, id]);
  });

  it("one sent after it waits for it, and goes at once if it's cancelled", async () => {
    fresh();
    const { going, upload, on } = uploads();
    const sent: string[] = [];
    const say = (text: string) => async () => void sent.push(text);
    sendNow(chat, [], { text: "one", files: attached(chat, "a.mp4"), upload, deliver: say("one") });
    sendNow(chat, [], { text: "two", deliver: say("two") });
    await on(1);
    expect(sent).toEqual([]);
    going[0]!.land();
    await vi.waitFor(() => expect(sent).toEqual(["one", "two"]));
    const { id } = sendNow(chat, [], { text: "three", files: attached(chat, "b.mp4"), upload, deliver: say("three") });
    sendNow(chat, [], { text: "four", deliver: say("four") });
    await on(2);
    editSent(id);
    await vi.waitFor(() => expect(sent).toEqual(["one", "two", "four"]));
  });
});
