// Follow-ups are uploaded once by sentNow, then belong to the serving machine.
// Only watch a queue while it has work. Its delivery never depends on this page.
import { useEffect, useRef, useState } from "react";

import type { ChatFile } from "./chatFiles";
import type { ChatQuote } from "./chatQuotes";
import { restoreQueued, Unanswered } from "./sentNow";
import { call } from "./teamApi";

type Uploaded = Pick<ChatFile, "name" | "kind" | "size" | "landed">;
type Item = Context & {
  id: string;
  text: string;
  files: Uploaded[];
  failure?: string;
  sending?: boolean;
};
type Context = { version?: string; focus?: { selected: string[] }; text?: string };
export interface FollowUps {
  lane: "idea" | "thumbnail" | "script";
  id: string;
  // Capture the version or the selected clips at Send, before the files go up.
  capture?: (text: string, quotes: ChatQuote[]) => Context;
  started: () => void;
}
const EMPTY: Item[] = [];

// An upload can finish after the component that sent it has closed. Publish
// each confirmed change to whichever view of that chat is now mounted.
const writes = new Map<string, Promise<void>>();
const eventFor = (path: string) => "edit:queue:" + path;

async function request(path: string, body?: unknown) {
  const items = await call<Item[]>(body ? "POST" : "GET", path, body);
  if (!Array.isArray(items)) throw new Error("Edit didn't confirm the queue. Try again in a moment.");
  return items;
}

async function update(path: string, body: unknown) {
  const post = async () => {
    const detail = await request(path, body);
    window.dispatchEvent(new CustomEvent(eventFor(path), { detail }));
  };
  const previous = writes.get(path);
  const pending = previous ? previous.then(post, post) : post();
  writes.set(path, pending);
  try {
    await pending;
  } finally {
    if (writes.get(path) === pending) writes.delete(path);
  }
}

export function useFollowUps(options: FollowUps | undefined, composer: string) {
  const path = options && "/api/chat-queue/" + options.lane + "/" + encodeURIComponent(options.id);
  const [view, setView] = useState<{ path: string; items: Item[] }>();
  const latest = useRef(options);
  latest.current = options;

  useEffect(() => {
    if (!path) return;
    let order = 0;
    let previous = EMPTY;
    let timer: number | undefined;
    const show = (items: Item[]) => {
      order++;
      window.clearTimeout(timer);
      previous = items;
      setView({ path, items });
      if (items.length && !items[0]?.failure) timer = window.setTimeout(read, 1000);
    };
    const read = () => {
      const token = ++order;
      void request(path).then((items) => {
        if (order !== token) return;
        if (previous.some((item) => !items.some((one) => one.id === item.id))) latest.current?.started();
        show(items);
      }, (error: unknown) => {
        if (order === token && (previous.length || error instanceof TypeError)) timer = window.setTimeout(read, 3000);
      });
    };
    const changed = (event: Event) => show((event as CustomEvent<Item[]>).detail);
    window.addEventListener(eventFor(path), changed);
    window.addEventListener("edit:connected", read);
    read();
    return () => {
      order++;
      window.clearTimeout(timer);
      window.removeEventListener(eventFor(path), changed);
      window.removeEventListener("edit:connected", read);
    };
  }, [path]);

  if (!path) return undefined;
  const items = view?.path === path ? view.items : EMPTY;
  const change = (body: unknown) => update(path, body);
  const cancel = (id: string) => change({ action: "cancel", id });
  return {
    items,
    cancel,
    steer: (id: string) => change({ action: "steer", id }),
    retry: (id: string) => change({ action: "retry", id }),
    edit: async (id: string) => {
      const item = items.find((one) => one.id === id);
      if (!item) return;
      await cancel(id);
      restoreQueued(composer, item.text, item.files, item.focus?.selected);
    },
    add: async (id: string, text: string, files: ChatFile[], context?: Context) => {
      const message = { id, text, ...context, files: files.map(({ name, kind, size, landed }) => ({ name, kind, size, landed })) };
      try {
        await change({ action: "add", message });
      } catch (error) {
        if (error instanceof TypeError) throw new Unanswered("Waiting for Edit to reconnect.");
        throw error;
      }
      return { queued: true, taken: true };
    },
  };
}
