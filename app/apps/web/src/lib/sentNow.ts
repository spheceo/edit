// A message shows the moment it's sent, and stays (Sphe, Nov 4: "when you send
// a prompt it should show up instantly"; Nov 17: "optimistic updates", never
// vanishing or doubling). One rule for every chat: the editor's, an idea's, a
// thumbnail's. Each message sent has its own client id; it shows (in the
// conversation, or in the queue when it waits for the turn) until the chat has
// it, by that id where the chat keeps ids (the editor's `send_id`), else by
// its words in a message newer than any there when it was sent. A send that
// fails leaves the message where it was, saying so, with Retry and Edit; one
// that got no answer goes again by itself once Edit's server is back, with
// the same id, so the server takes it once.
//
// Its files are only on this device until now (chatFiles.ts): sending puts
// them up first (`landing`, how far they've got, shown on the message), then
// sends the words. Nothing works on the message meanwhile, so it doesn't count
// as `sending`. Cancel, Edit and × stop the upload; one sent after it in the
// same chat waits for it, so the chat gets them in the order they were sent.

import { useEffect, useMemo } from "react";
import { create } from "zustand";

import type { AgentEntry } from "./agent";
import { landFiles, letGo, sentFiles, toLand, uploadedFile, type ChatFile, type Uploader } from "./chatFiles";
import type { ChatQuote } from "./chatQuotes";
import { quotesForEdit, type QuoteFocus } from "./chatQuotes";

/** No answer from Edit's server (not a refusal): the message goes again once it's back. */
export class Unanswered extends Error {}

/** A send's answer: `queued`, it waits in the chat's queue for the running turn (Edit V2). */
export type Delivered = { queued?: boolean; taken?: boolean } | void;

/** How much of a message's files is up. */
export interface Landing {
  loaded: number;
  total: number;
}

export interface Pending {
  /** The client id: the editor's `send_id`. */
  id: string;
  /** The chat it shows in (the conversation's key: a project's id, `idea:<id>`, `thumbnail:<id>`). */
  chat: string;
  /** The composer its words go back to on Edit (its own `chat`). */
  composer: string;
  text: string;
  at: number;
  attachments?: AgentEntry["attachments"];
  files: ChatFile[];
  /** How its files go up: into the project (idea, thumbnail, script) it was sent in, whatever is open by then. */
  upload?: Uploader;
  /** Its files are going up (or it waits for an earlier message's): bytes sent, of all there are. */
  landing?: Landing;
  quotes: ChatQuote[];
  /** Shown in the queue above the composer, not the conversation. */
  queued: boolean;
  /** Whether it waits for a turn, asked again once its files are up (a turn may have ended or begun meanwhile). */
  queues?: () => boolean;
  /** "sent": the server answered; it shows until the chat has it. */
  state: "sending" | "sent" | "failed";
  /** Why it didn't go, in plain words. */
  failure?: string;
  /** It got no answer: it goes again by itself once the server's back (`resends`). */
  offline: boolean;
  /** Taken out while still on its way (a queued one's ×): taken out on the server too once it's there. */
  cancelled: boolean;
  /** The newest of the person's messages when it was sent (the chat's clock), for chats without ids. */
  newest: number;
  /** The server takes the same id once, so sending it again is safe. */
  resends: boolean;
  deliver: (id: string) => Promise<Delivered>;
  /** Taken out on the server (a queued one cancelled while on its way). */
  cancel?: (id: string) => void;
}

const usePending = create<Record<string, Pending[] | undefined>>(() => ({}));
const NONE: Pending[] = [];

/** Words sent back to a composer (Edit on a message that didn't go), taken by the composer showing that chat. */
export interface Returned {
  /** The whole message, with its quotes in the places the person put them. */
  words: string;
  files: ChatFile[];
  quotes: ChatQuote[];
}
const useReturned = create<Record<string, Returned[] | undefined>>(() => ({}));
export const useReturnedOf = (composer: string) => useReturned((state) => state[composer]);
export function takeReturned(composer: string): Returned[] {
  const given = useReturned.getState()[composer] ?? [];
  if (given.length > 0) useReturned.setState({ [composer]: undefined });
  return given;
}
export function returnToComposer(composer: string, given: Returned): void {
  useReturned.setState((state) => ({ [composer]: [...(state[composer] ?? []), given] }));
}

/** A confirmed removal returns the same words, quote chips and uploaded files in every chat. */
export function restoreQueued(composer: string, text: string, attached: Parameters<typeof uploadedFile>[0][], focus?: QuoteFocus): void {
  returnToComposer(composer, { words: text, files: attached.map(uploadedFile), quotes: quotesForEdit(text, focus) });
}

const newId = () => Array.from(crypto.getRandomValues(new Uint8Array(12)), (byte) => byte.toString(16).padStart(2, "0")).join("");

const find = (id: string): Pending | undefined => Object.values(usePending.getState()).flatMap((list) => list ?? []).find((one) => one.id === id);

function change(id: string, patch: Partial<Pending>): Pending | undefined {
  const now = find(id);
  if (now === undefined) return undefined;
  const next = { ...now, ...patch };
  usePending.setState((state) => ({ [now.chat]: (state[now.chat] ?? []).map((one) => (one.id === id ? next : one)) }));
  return next;
}

function remove(id: string): Pending | undefined {
  const now = find(id);
  if (now !== undefined) usePending.setState((state) => ({ [now.chat]: (state[now.chat] ?? []).filter((one) => one.id !== id) }));
  return now;
}

const messageOf = (error: unknown) => (error instanceof Error ? error.message : String(error));

/** The messages being delivered now: how to stop one's upload, and when it's through. */
const delivering = new Map<string, { stop: AbortController; done: Promise<void> }>();

/** Sends (or sends again) message `id`: it shows as sending, then sent, or failed with why. */
function deliver(id: string): void {
  const stop = new AbortController();
  const done = attempt(id, stop.signal).finally(() => delivering.get(id)?.stop === stop && delivering.delete(id));
  delivering.set(id, { stop, done });
}

/** `work` done, or `signal` aborted. */
const orStopped = (work: Promise<unknown>, signal: AbortSignal): Promise<unknown> =>
  Promise.race([work, new Promise((_, reject) => signal.addEventListener("abort", () => reject(signal.reason), { once: true }))]);

/** Puts `one`'s files up, once the messages sent before it that are still doing so (`ahead`) have gone. */
async function land({ id, files, upload, queues }: Pending, ahead: Promise<void>[], signal: AbortSignal): Promise<void> {
  if (ahead.length > 0) await orStopped(Promise.all(ahead), signal);
  let shown = -1;
  if (upload !== undefined)
    await landFiles(files, upload, signal, (loaded, total) => {
      // A whole percent at a time: each redraws the message.
      const percent = Math.floor((loaded / total) * 100);
      if (percent !== shown) change(id, { landing: { loaded, total } });
      shown = percent;
    });
  signal.throwIfAborted();
  change(id, { landing: undefined, ...(queues === undefined ? {} : { queued: queues() }) });
}

async function attempt(id: string, signal: AbortSignal): Promise<void> {
  const given = find(id);
  if (given === undefined) return;
  const sentBefore = pendingOf(given.chat);
  const ahead = sentBefore.slice(0, sentBefore.indexOf(given)).flatMap((one) => (one.landing === undefined && !given.queued ? [] : (delivering.get(one.id)?.done ?? [])));
  const lands = ahead.length > 0 || toLand(given.files).length > 0;
  const one = change(id, { state: "sending", failure: undefined, offline: false, landing: lands ? { loaded: 0, total: 0 } : undefined })!;
  try {
    if (lands) await land(one, ahead, signal);
    const answer = await one.deliver(id);
    sentFiles(one.files);
    const queued = answer?.queued ?? find(id)?.queued ?? one.queued;
    const now = change(id, { state: "sent", queued });
    // Taken out while on its way: out of the server's queue too, now that it's there.
    if (now?.cancelled && queued) {
      remove(id);
      now.cancel?.(id);
    } else if (answer?.taken) {
      // The server returned the complete queue. It can drain before a closed chat reopens.
      forgetSent(id);
    }
  } catch (error) {
    if (find(id)?.cancelled) {
      remove(id);
      return;
    }
    change(id, { state: "failed", landing: undefined, failure: messageOf(error), offline: error instanceof Unanswered });
  }
}

/** Shows a message in `chat` now and sends it; `entries` is the chat as it is, so its landing can be told. */
export function sendNow(
  chat: string,
  entries: AgentEntry[],
  given: {
    text: string;
    composer?: string;
    attachments?: AgentEntry["attachments"];
    files?: ChatFile[];
    upload?: Uploader;
    quotes?: ChatQuote[];
    queues?: () => boolean;
    resends?: boolean;
    deliver: Pending["deliver"];
    cancel?: Pending["cancel"];
  },
): Pending {
  const one: Pending = {
    id: newId(),
    chat,
    composer: given.composer ?? chat,
    text: given.text,
    at: Date.now(),
    ...(given.attachments !== undefined && given.attachments.length > 0 ? { attachments: given.attachments } : {}),
    files: given.files ?? [],
    ...(given.upload === undefined ? {} : { upload: given.upload }),
    quotes: given.quotes ?? [],
    queued: given.queues?.() === true,
    ...(given.queues === undefined ? {} : { queues: given.queues }),
    state: "sending",
    offline: false,
    cancelled: false,
    newest: newestAsked(entries),
    resends: given.resends === true,
    deliver: given.deliver,
    ...(given.cancel === undefined ? {} : { cancel: given.cancel }),
  };
  usePending.setState((state) => ({ [chat]: [...(state[chat] ?? []), one] }));
  deliver(one.id);
  return one;
}

/** Retry: sent again, with the same id. */
export function retrySent(id: string): void {
  if (find(id)?.state === "failed") deliver(id);
}

/** Out of the chat: its upload stops; one already past that is taken out of the server's queue once it's there. */
function takeOut(id: string): Pending | undefined {
  const one = find(id);
  if (one?.state !== "sending") return remove(id);
  change(id, { cancelled: true });
  if (one.landing !== undefined) delivering.get(id)?.stop.abort();
  return one;
}

/** Edit, or Cancel while its files go up: out of the chat, its words, files and quotes back in its composer. */
export function editSent(id: string): void {
  const one = takeOut(id);
  if (one === undefined) return;
  returnToComposer(one.composer, { words: one.text, files: one.files, quotes: one.quotes });
}

/** One the server took whose copy the chat, read again, still doesn't show: the server's chat is what's so. */
export function forgetSent(id: string): void {
  if (find(id)?.state === "sent") letGo(remove(id)!.files);
}

/** One whose chat shows it itself from here (a script's job): no longer shown as sent here. */
export function handOver(id: string): void {
  remove(id);
}

/** A queued one's ×: gone now, its files with it. */
export function cancelSent(id: string): void {
  letGo(takeOut(id)?.files ?? []);
}

/** The messages shown in `chat` that it doesn't have yet, in the order sent. */
export const usePendingOf = (chat: string) => usePending((state) => state[chat] ?? NONE);
export const pendingOf = (chat: string) => usePending.getState()[chat] ?? NONE;

/** The newest of the person's messages a chat holds (by its own clock). */
function newestAsked(entries: AgentEntry[]): number {
  return entries.reduce((latest, entry) => (entry.kind === "user" ? Math.max(latest, entry.at ?? 0) : latest), 0);
}

/**
 * The ids of `pending` the chat now has: its `send_id` in the conversation or
 * the queue; where the chat keeps no ids, a message of the person's newer than
 * any there when it was sent, with its words (or any such message, once the
 * server has answered), each claimed once.
 */
export function landedIds(pending: readonly Pending[], entries: readonly AgentEntry[], queue: readonly { send_id?: string }[] = []): Set<string> {
  const landed = new Set<string>();
  if (pending.length === 0) return landed;
  const ids = new Set<string>();
  for (const entry of entries) if (entry.send_id !== undefined) ids.add(entry.send_id);
  for (const one of queue) if (one.send_id !== undefined) ids.add(one.send_id);
  const loose = entries.filter((entry) => entry.kind === "user" && entry.send_id === undefined);
  const claimed = new Set<AgentEntry>();
  for (const one of pending) {
    // Its files are still going up: whatever the chat has, it isn't this one.
    if (one.landing !== undefined) continue;
    if (ids.has(one.id)) {
      landed.add(one.id);
      continue;
    }
    if (one.resends) continue;
    const words = one.text.trim();
    const newer = loose.filter((entry) => !claimed.has(entry) && (entry.at ?? 0) > one.newest);
    const match = newer.find((entry) => entry.text.trim() === words) ?? (one.state === "sent" ? newer[0] : undefined);
    if (match !== undefined) {
      claimed.add(match);
      landed.add(one.id);
    }
  }
  return landed;
}

/** Drops what `chat` now has. */
export function settleSent(chat: string, entries: readonly AgentEntry[], queue?: readonly { send_id?: string }[]): void {
  const list = pendingOf(chat);
  if (list.length === 0) return;
  const landed = landedIds(list, entries, queue);
  if (landed.size === 0) return;
  // The chat's own copy shows its pictures from here (one taken back to the composer keeps its own).
  for (const one of list) if (landed.has(one.id) && !one.cancelled) letGo(one.files);
  usePending.setState((state) => ({ [chat]: (state[chat] ?? []).filter((one) => !landed.has(one.id)) }));
}

/** Whether `chat` has a message on screen in its conversation, on its way, it doesn't have yet (a turn about to start). */
export function sending(chat: string, entries: readonly AgentEntry[]): boolean {
  const list = pendingOf(chat).filter((one) => !one.queued && one.landing === undefined && one.state !== "failed");
  if (list.length === 0) return false;
  const landed = landedIds(pendingOf(chat), entries);
  return list.some((one) => !landed.has(one.id));
}

/** A message on screen before its chat has it, as an entry: the same object while it doesn't change (TurnView skips it). */
const asEntries = new WeakMap<Pending, AgentEntry>();
function entryOf(one: Pending): AgentEntry {
  const made = asEntries.get(one);
  if (made !== undefined) return made;
  const entry: AgentEntry = {
    id: `sent-${one.id}`,
    kind: "user",
    text: one.text,
    at: one.at,
    updated: one.at,
    send_id: one.id,
    ...(one.attachments === undefined ? {} : { attachments: one.attachments }),
    ...(one.state === "sent" ? {} : { pending: one.state }),
    ...(one.failure === undefined ? {} : { failure: one.failure }),
    ...(one.offline ? { offline: true } : {}),
    ...(one.landing === undefined ? {} : { landing: one.landing }),
  };
  asEntries.set(one, entry);
  return entry;
}

/**
 * The chat's entries with what was sent and it doesn't have yet, at its end;
 * `queued`, those waiting in the queue (not yet in `queue`, the server's).
 * What lands is dropped. `sending`: one is with the chat, a turn about to
 * start; `holding`: one is anywhere on its way (its files still going up).
 * `running` with a server's queue: one whose files are going up shows there,
 * where it's headed, never as the turn that's running. `send` shows a message
 * and sends it.
 */
export function useSentNow(chat: string, entries: AgentEntry[], queue?: readonly { send_id?: string }[], running = false) {
  const list = usePendingOf(chat);
  const landed = useMemo(() => landedIds(list, entries, queue), [list, entries, queue]);
  useEffect(() => {
    if (landed.size > 0) settleSent(chat, entries, queue);
  }, [chat, landed, entries, queue]);
  const waiting = useMemo(() => list.filter((one) => !landed.has(one.id) && !one.cancelled), [list, landed]);
  const headed = running && queue !== undefined;
  const queued = useMemo(() => waiting.filter((one) => one.queued || (headed && one.landing !== undefined)), [waiting, headed]);
  const shown = useMemo(() => {
    const extra = waiting.filter((one) => !queued.includes(one));
    return extra.length === 0 ? entries : [...entries, ...extra.map(entryOf)];
  }, [entries, waiting, queued]);
  return {
    entries: shown,
    sending: waiting.some((one) => !one.queued && one.landing === undefined && one.state !== "failed"),
    holding: waiting.some((one) => one.state !== "failed"),
    queued,
    send: (given: Parameters<typeof sendNow>[2]) => sendNow(chat, entries, given),
  };
}

// Back from a restart or a dropped connection: what got no answer goes again, by itself (the server takes each id once).
if (typeof window !== "undefined") {
  window.addEventListener("edit:connected", () => {
    for (const list of Object.values(usePending.getState())) for (const one of list ?? []) if (one.state === "failed" && one.offline && one.resends) deliver(one.id);
  });
}
