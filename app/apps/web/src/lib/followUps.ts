// Follow-ups are uploaded once by sentNow, then belong to the serving machine.
// Only watch a queue while it has work. Its delivery never depends on this page.
import { useEffect, useRef, useState } from "react";

import type { ChatFile } from "./chatFiles";
import type { ChatQuote } from "./chatQuotes";
import { restoreQueued, Unanswered } from "./sentNow";
import { call } from "./teamApi";

type Uploaded = Pick<ChatFile, "name" | "kind" | "size" | "landed">;
type Item = {
  id: string;
  text: string;
  files: Uploaded[];
  failure?: string;
  sending?: boolean;
};
type Context = { version?: string; focus?: unknown; text?: string };
export interface FollowUps {
  lane: "idea" | "thumbnail" | "script";
  id: string;
  // Capture the version or the selected clips at Send, before the files go up.
  capture?: (text: string, quotes: ChatQuote[]) => Context;
  started: () => void;
}
const EMPTY: Item[] = [];

export function useFollowUps(options: FollowUps | undefined, composer: string) {
  const path = options && '/api/chat-queue/' + options.lane + '/' + encodeURIComponent(options.id);
  const [view, setView] = useState<{ path: string; items: Item[] }>();
  const items = view?.path === path ? view?.items ?? EMPTY : EMPTY;
  const latest = useRef(options);
  latest.current = options;
  const current = useRef(path);
  current.current = path;
  const order = useRef(0);
  const change = async (body?: unknown) => {
    const token = ++order.current;
    const next = await call<Item[]>(body ? "POST" : "GET", path!, body);
    if (!Array.isArray(next)) throw new Error("Edit didn't confirm the queue. Try again in a moment.");
    if (current.current === path && order.current === token) {
      setView({ path: path!, items: next });
      if (!body && items.some((item) => !next.some((one) => one.id === item.id))) latest.current?.started();
    }
  };
  const refresh = useRef(change);
  refresh.current = change;
  useEffect(() => {
    if (!path) return;
    current.current = path;
    const read = () => void refresh.current().catch(() => {});
    read();
    window.addEventListener("edit:connected", read);
    return () => {
      current.current = undefined;
      window.removeEventListener("edit:connected", read);
    };
  }, [path]);
  useEffect(() => {
    if (!path || !items.length || items[0]?.failure) return;
    let active = true;
    let timer: number;
    const read = () => void refresh.current().catch(() => {
      if (active) timer = window.setTimeout(read, 3000);
    });
    timer = window.setTimeout(read, 1000);
    return () => { active = false; window.clearTimeout(timer); };
  }, [items, path]);

  if (!options) return undefined;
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
      restoreQueued(composer, item.text, item.files);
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
