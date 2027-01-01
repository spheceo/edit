// What a person's bots are told of: something finished, needs an answer, went wrong for good, was given feedback, or
// its computer went offline in the middle of it. Never something Edit is trying again by itself: a bot that asks how
// it's going is told that (get_status). "finished" is never said of work whose agent is still at it: a version shared in
// the middle is "shared", and its full-quality file landing behind it "full_quality". "stalled" is something that runs and gets nowhere (the server's stalls.rs).
//
// A computer says what happened (`POST /v1/bots/events`, the server's bots.rs) to its person's `BotEvents` object,
// which keeps the last of them (`KEEP`, a week), so a bot that can't be woken catches up by asking, and tells the bots
// that asked to be told:
//
//  - by MCP Events' webhooks (`events/subscribe`; ChatGPT, Claude Code): signed as Standard Webhooks, the address made
//    to prove itself first, retried, and let go when the subscription runs out;
//  - by a plain POST with a bearer key (the notify_me tool): what a Grok Bot routine's webhook trigger takes. One is
//    sent as it's set up, so an address or key that's wrong is said then, not found out by hearing nothing. A bot that
//    may not read its own key (Grok Bot has it only as a shell variable, or as something its browser fills in, #221) is
//    given an address to hand it to (`askForKey`): one use, an hour, a POST from its shell or a page with one field.
//
// A bot hears of its own work (what it started or messaged) unless it asks for everything, and of every kind of work
// unless it names some (`kinds`). Being woken costs the person, so "full_quality" wakes only a bot that names it: the
// share was told already, and get_status and recent_events say when its file is up (#328). Before anything is sent the
// accounts site is asked whether the bot is still connected; one that isn't loses everything kept for it here.

import { issuer } from "../auth";
import type { D1 } from "../db/d1";
import type { DevicesEnv, Listed } from "../devices";
import { isObject, json } from "../http";
import type { TrelloEnv } from "../trello";
import type { Ctx } from "./computers";
import type { Kind } from "./work";

interface Namespace {
  idFromName(name: string): unknown;
  get(id: unknown): { fetch(request: Request): Promise<Response> };
}

export interface BotsEnv extends DevicesEnv, TrelloEnv {
  /** The reviews' database (work.ts `fullQuality`). */
  DB?: D1;
  /** One `BotEvents` object per person (by their account id). */
  BOTS?: Namespace;
  /** Files problems on Edit's GitHub (reports.ts): a fine-grained token for that repository's issues alone. */
  GITHUB_ISSUES_TOKEN?: string;
}

/** An MCP Events error: its code, and `data` for the ones that carry some. */
export class EventError extends Error {
  constructor(
    readonly code: number,
    message: string,
    readonly data?: Record<string, unknown>,
  ) {
    super(message);
  }
}
const INVALID = -32602;
const NOT_FOUND = -32023;
const EXHAUSTED = -32025;
const UNSUPPORTED = -32026;
const CALLBACK = -32027;

export const WHATS = ["finished", "shared", "full_quality", "needs_answer", "stalled", "failed", "feedback", "offline"] as const;
type What = (typeof WHATS)[number];
/** What an address is sent when it names none. */
const TOLD: readonly What[] = WHATS.filter((one) => one !== "full_quality");
/** The kinds of work, as they start its name (`thumbnail:…`). */
export const KINDS = ["edit", "script", "idea", "thumbnail"] as const satisfies readonly Kind[];
const NAME = "work.updated";
const WORK = /^(?:edit|script|idea|thumbnail):[A-Za-z0-9_-]{3,80}$/u;

/** What can be subscribed to (`events/list`): one kind, narrowed by its arguments. */
export const EVENTS = [
  {
    name: NAME,
    title: "Work in Edit updated",
    description: "Something in Edit finished, was shared for review while its agent works on, needs an answer, stalled (no further for a while, running or tried again and again), failed for good, got feedback, or its computer went offline mid-work. Each thing is one event. Not sent at first for problems Edit is retrying by itself.",
    delivery: ["webhook", "poll"],
    inputSchema: {
      type: "object",
      properties: {
        work: { type: "string", description: "Only this piece of work, like edit:p123. Leave out for all of it." },
        which: { type: "string", enum: ["mine", "all"], default: "mine", description: "mine: work this bot started or messaged. all: everything of the person's in Edit." },
        what: { type: "array", items: { type: "string", enum: [...WHATS] }, description: "Only these. Leave out for all but full_quality, which a webhook is sent only when it's named here." },
        kinds: { type: "array", items: { type: "string", enum: [...KINDS] }, description: "Only these kinds of work, like [\"edit\", \"script\"]. Leave out for all." },
      },
      additionalProperties: false,
    },
    payloadSchema: {
      type: "object",
      properties: {
        what: { type: "string", enum: [...WHATS] },
        work: { type: "string", description: "Pass it to get_status, read_conversation, answer_question or get_feedback." },
        text: { type: "string" },
        computer: { type: "string" },
        link: { type: "string" },
        review_link: { type: "string", description: "When it was shared for review, in the turn that finished too, or its full-quality file landed there: the link to send people." },
        agent_working: { type: "boolean", description: "Whether its agent is still at it. While true, what was shared may not be the last of it." },
        rev: { type: "integer", description: "The edit's revision when this happened: it grows with every change to the edit." },
        full_quality: { type: "boolean", description: "With review_link: whether the full-quality video can be downloaded there yet. Mostly false at first. get_status says when it's up, and so does a full_quality event." },
      },
      required: ["what", "work", "text"],
    },
  },
];

/** Which events a bot asked for. */
interface Filter {
  work: string | null;
  which: "mine" | "all";
  what: What[];
  /** Left out when it's every kind: a subscription is found again by its filter, and those from before had none. */
  kinds?: Kind[];
}

function filterOf(value: unknown): Filter {
  const given = isObject(value) ? value : {};
  for (const key of Object.keys(given)) if (!["work", "which", "what", "kinds"].includes(key)) throw new EventError(INVALID, `${NAME} takes no ${key}.`);
  const work = given.work ?? null;
  if (work !== null && (typeof work !== "string" || !WORK.test(work))) throw new EventError(INVALID, "work is a piece of work in Edit, like edit:p123.");
  const which = given.which ?? "mine";
  if (which !== "mine" && which !== "all") throw new EventError(INVALID, "which is mine or all.");
  const what = given.what ?? [];
  if (!Array.isArray(what) || !what.every((one): one is What => (WHATS as readonly unknown[]).includes(one))) throw new EventError(INVALID, `what is a list of: ${WHATS.join(", ")}.`);
  const kinds = given.kinds ?? [];
  if (!Array.isArray(kinds) || !kinds.every((one): one is Kind => (KINDS as readonly unknown[]).includes(one))) throw new EventError(INVALID, `kinds is a list of: ${KINDS.join(", ")}.`);
  const some = KINDS.filter((one) => kinds.includes(one));
  return { work, which, what: WHATS.filter((one) => what.includes(one)), ...(some.length === 0 || some.length === KINDS.length ? {} : { kinds: some }) };
}

/** An address of the bot's: https on a public name. Edit's own, a bare IP or this network's never. */
export function goodAddress(given: unknown): string | null {
  if (typeof given !== "string" || given.length > 2_000) return null;
  let url: URL;
  try {
    url = new URL(given);
  } catch {
    return null;
  }
  const host = url.hostname.toLowerCase().replace(/\.$/u, "");
  if (url.protocol !== "https:" || url.username !== "" || url.password !== "" || url.port !== "") return null;
  if (!host.includes(".") || host.startsWith("[") || /^[\d.]+$/u.test(host)) return null;
  if (/(?:^|\.)(?:localhost|local|internal|lan|home|arpa|spheceo\.com|sphe-g-personal\.workers\.dev)$/u.test(host)) return null;
  url.hash = "";
  return url.href;
}

/** The signing key in `whsec_…`: 24 to 64 bytes. */
function keyOf(secret: unknown): Uint8Array<ArrayBuffer> | null {
  if (typeof secret !== "string" || !secret.startsWith("whsec_")) return null;
  try {
    const key = Uint8Array.from(atob(secret.slice(6)), (char) => char.charCodeAt(0));
    return key.length >= 24 && key.length <= 64 ? key : null;
  } catch {
    return null;
  }
}

const base64 = (bytes: ArrayBuffer) => btoa(String.fromCharCode(...new Uint8Array(bytes)));

async function signature(secret: string, id: string, seconds: number, body: string): Promise<string> {
  const key = keyOf(secret);
  if (key === null) return "";
  const signing = await crypto.subtle.importKey("raw", key, { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
  return `v1,${base64(await crypto.subtle.sign("HMAC", signing, new TextEncoder().encode(`${id}.${seconds}.${body}`)))}`;
}

/** Equal without saying where they differ. */
async function same(a: string, b: string): Promise<boolean> {
  const [one, two] = await Promise.all([a, b].map(async (text) => new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text)))));
  return one.reduce((sum, byte, at) => sum | (byte ^ two[at]), 0) === 0;
}

const random = () => [...crypto.getRandomValues(new Uint8Array(16))].map((byte) => byte.toString(16).padStart(2, "0")).join("");

async function hashed(...parts: string[]): Promise<string> {
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(JSON.stringify(parts))));
  return [...digest.slice(0, 12)].map((byte) => byte.toString(16).padStart(2, "0")).join("");
}

// ---- The person's object ----------

interface Kept {
  seq: number;
  id: string;
  what: What;
  work: string;
  text: string;
  at: number;
  machine: string;
  computer: string;
  /** The review link it put up. */
  review?: string;
  /** Whether that link has its full-quality file. */
  full?: boolean;
  /** Whether its agent was still at it, and the edit's revision then. */
  working?: boolean;
  rev?: number;
}

interface Hook {
  id: string;
  /** "mcp": signed MCP Events; "bearer": a plain POST with `secret` as its bearer key. */
  kind: "mcp" | "bearer";
  connection: string;
  url: string;
  secret: string;
  /** The secret before this one, signing too until then. */
  old?: { secret: string; until: number };
  filter: Filter;
  until: number | null;
  failedSince: number | null;
  lastAt: number | null;
  lastError: string | null;
}

/** An address a webhook's key is awaited at, kept in an object of its own, named by the address. */
interface Ticket {
  sub: string;
  connection: string;
  url: string;
  arguments: unknown;
  until: number;
  tries: number;
}

interface Sending {
  id: string;
  hook: string;
  seq: number;
  tries: number;
  due: number;
}

/** Work a bot has going: watched for its computer going offline. */
interface Open {
  work: string;
  machine: string;
  computer: string;
  since: number;
  missed: number;
}

/** The computer a bot last had work started, messaged or moved on: where it is until another saves it (work.ts). */
export interface Placed {
  machine: string;
  at: number;
}

interface Storage {
  get<T>(key: string): Promise<T | undefined>;
  put(key: string, value: unknown): Promise<void>;
  delete(key: string): Promise<boolean>;
  list<T>(options: { prefix: string }): Promise<Map<string, T>>;
  getAlarm(): Promise<number | null>;
  setAlarm(at: number): Promise<void>;
}

const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
/** The events kept, and for how long. */
const KEEP = 500;
const KEEP_MS = 7 * 24 * HOUR;
/** Waits between tries of one delivery; after the last it's let go (the bot catches up by asking). */
const TRIES = [10_000, MINUTE, 5 * MINUTE, 15 * MINUTE, HOUR, 4 * HOUR];
const SEND_MS = 10_000;
/** Addresses a bot may have, and pieces of work remembered as its own. */
const HOOKS = 10;
const MINE = 300;
/** Work whose computer is remembered (`placed`), the latest. */
const PLACED = 600;
/** A subscription's life when it doesn't say, and the most it may ask. */
const LIFE_MS = 24 * HOUR;
const LONGEST_MS = 30 * 24 * HOUR;
/** An address that has failed this long is let go. */
const DEAD_MS = 3 * 24 * HOUR;
/** How often computers with work going are looked for; two misses in a row are offline. */
const WATCH_MS = 2 * MINUTE;
const OPEN_MS = 24 * HOUR;
const CONNECTED_MS = MINUTE;
/** An address for a key works this long, and for this many keys that weren't taken. */
const TICKET_MS = HOUR;
const TICKET_TRIES = 5;
/** The longest a bot asking what's new is held for something to happen: under the minute most clients give a call. */
const WAIT_MS = 45_000;
/** The problems one person's bots and computers may report in a day. */
const REPORTS = 20;

/** What came of a test message that wasn't taken, in words. */
const REFUSALS: Record<string, string> = {
  http_4xx: "was refused (a 4xx answer: often the wrong key)",
  http_5xx: "got a server error (5xx)",
  gone_410: "got the answer that it's gone (410)",
  gone_413: "was refused as too big (413)",
  timeout: "got no answer in 10 seconds",
  connection_refused: "couldn't be delivered",
};

const eventKey = (seq: number) => `event:${String(seq).padStart(12, "0")}`;
const plainFetch = ((input: string | URL | Request, init?: RequestInit) => fetch(input, init)) as typeof fetch;

export class BotEvents {
  private readonly connected = new Map<string, { at: number; yes: boolean }>();
  /** Bots asking what's new, held until something is told (`pollOrWait`). */
  private readonly waiting = new Set<() => void>();

  constructor(
    private readonly state: { storage: Storage },
    private readonly env: BotsEnv,
    private readonly fetcher: typeof fetch = plainFetch,
    private readonly now: () => number = Date.now,
  ) {}

  async fetch(request: Request): Promise<Response> {
    const op = new URL(request.url).pathname.slice(1);
    const given = (await request.json()) as Record<string, unknown>;
    try {
      if (typeof given.sub === "string") await this.state.storage.put("sub", given.sub);
      return json(200, await this.act(op, given));
    } catch (error) {
      if (error instanceof EventError) return json(400, { code: error.code, message: error.message, data: error.data });
      throw error;
    }
  }

  private async act(op: string, given: Record<string, unknown>): Promise<unknown> {
    const connection = String(given.connection ?? "");
    if (op === "tell") return this.tell(given as unknown as Omit<Kept, "seq"> & { of?: string });
    if (op === "mine") return this.mark(connection, given as unknown as Omit<Open, "since" | "missed">, given.watch !== false);
    if (op === "placed") return (await this.state.storage.get<Record<string, Placed>>("placed")) ?? {};
    if (op === "poll") return this.pollOrWait(connection, given);
    if (op === "subscribe") return this.subscribe(connection, given);
    if (op === "unsubscribe") return this.unsubscribe(connection, given);
    if (op === "hook") return this.hook(connection, given);
    if (op === "latest") return this.newest();
    if (op === "hooks") return { hooks: (await this.hooks(connection)).filter((one) => one.kind === "bearer").map((one) => ({ url: one.url, which: one.filter.which, what: one.filter.what.length === 0 ? TOLD : one.filter.what, kinds: one.filter.kinds ?? [...KINDS], last_sent: one.lastAt === null ? null : new Date(one.lastAt).toISOString(), last_error: one.lastError })) };
    if (op === "reporting") return this.reporting();
    if (op === "ticket_open") {
      const until = this.now() + TICKET_MS;
      await this.state.storage.put("ticket", { ...(given.ticket as Omit<Ticket, "until" | "tries">), until, tries: 0 } satisfies Ticket);
      await this.state.storage.setAlarm(until);
      return {};
    }
    if (op === "ticket") return { ticket: await this.ticket() };
    if (op === "ticket_try") {
      const ticket = await this.ticket();
      if (ticket === null) return { ticket };
      await this.state.storage.put("ticket", { ...ticket, tries: ticket.tries + 1 });
      return { ticket };
    }
    if (op === "ticket_used") return { used: await this.state.storage.delete("ticket") };
    if (op === "unhook") return this.unhook(connection, typeof given.url === "string" ? given.url : null);
    throw new EventError(INVALID, "not a thing to ask");
  }

  private async ticket(): Promise<Ticket | null> {
    const ticket = await this.state.storage.get<Ticket>("ticket");
    return ticket === undefined || ticket.until <= this.now() || ticket.tries >= TICKET_TRIES ? null : ticket;
  }

  // ---- what happened

  private async events(): Promise<Kept[]> {
    return [...(await this.state.storage.list<Kept>({ prefix: "event:" })).values()].sort((a, b) => a.seq - b.seq);
  }

  private async latest(): Promise<number> {
    return (await this.state.storage.get<number>("seq")) ?? 0;
  }

  private async tell(given: Omit<Kept, "seq"> & { of?: string }): Promise<unknown> {
    const { storage } = this.state;
    // A script that became an edit: whoever's script it was, the edit is theirs too.
    if (given.of !== undefined) {
      let any = false;
      for (const [key, mine] of await storage.list<Record<string, number>>({ prefix: "mine:" })) {
        if (mine[given.of] === undefined) continue;
        await storage.put(key, { ...mine, [given.work]: this.now() });
        any = true;
      }
      await storage.delete(`open:${given.of}`);
      if (any) await storage.put(`open:${given.work}`, { work: given.work, machine: given.machine, computer: given.computer, since: this.now(), missed: 0 } satisfies Open);
      await this.wake();
      return {};
    }
    const events = await this.events();
    if (events.some((one) => one.id === given.id)) return {};
    const seq = (await this.latest()) + 1;
    const kept: Kept = { seq, id: given.id, what: given.what, work: given.work, text: given.text, at: given.at, machine: given.machine, computer: given.computer, ...(given.review === undefined ? {} : { review: given.review }), ...(given.full === undefined ? {} : { full: given.full }), ...(given.working === undefined ? {} : { working: given.working }), ...(given.rev === undefined ? {} : { rev: given.rev }) };
    await storage.put("seq", seq);
    await storage.put(eventKey(seq), kept);
    const old = events.filter((one, at) => at < events.length + 1 - KEEP || one.at < this.now() - KEEP_MS);
    for (const one of old) await storage.delete(eventKey(one.seq));
    // Heard of, and no longer going: its computer going offline is nothing to say then.
    if (["finished", "needs_answer", "failed"].includes(kept.what)) await storage.delete(`open:${kept.work}`);
    for (const hook of await this.hooks()) {
      const named = hook.filter.what.length > 0 || TOLD.includes(kept.what);
      if (named && (await this.wants(hook.connection, hook.filter, kept))) await this.queue(hook, seq);
    }
    for (const heard of this.waiting) heard();
    await this.wake();
    return {};
  }

  private async wants(connection: string, filter: Filter, event: Kept): Promise<boolean> {
    if (filter.work !== null && filter.work !== event.work) return false;
    if (filter.what.length > 0 && !filter.what.includes(event.what)) return false;
    if (filter.kinds !== undefined && !filter.kinds.some((kind) => event.work.startsWith(`${kind}:`))) return false;
    return filter.which === "all" || filter.work !== null || (await this.state.storage.get<Record<string, number>>(`mine:${connection}`))?.[event.work] !== undefined;
  }

  /** Work a bot started or messaged: its own from now on, and going until something is heard of it. */
  private async mark(connection: string, given: Omit<Open, "since" | "missed">, watch: boolean): Promise<unknown> {
    const { storage } = this.state;
    const mine = { ...(await storage.get<Record<string, number>>(`mine:${connection}`)), [given.work]: this.now() };
    const newest = Object.entries(mine).sort((a, b) => b[1] - a[1]).slice(0, MINE);
    await storage.put(`mine:${connection}`, Object.fromEntries(newest));
    const placed = { ...(await storage.get<Record<string, Placed>>("placed")), [given.work]: { machine: given.machine, at: this.now() } };
    await storage.put("placed", Object.fromEntries(Object.entries(placed).sort((a, b) => b[1].at - a[1].at).slice(0, PLACED)));
    if (watch) await storage.put(`open:${given.work}`, { work: given.work, machine: given.machine, computer: given.computer, since: this.now(), missed: 0 } satisfies Open);
    await this.wake();
    return {};
  }

  /** One more problem reported: so many a day (reports.ts). */
  private async reporting(): Promise<unknown> {
    const day = new Date(this.now()).toISOString().slice(0, 10);
    const before = await this.state.storage.get<{ day: string; count: number }>("reports");
    const count = before?.day === day ? before.count + 1 : 1;
    if (count > REPORTS) throw new EventError(EXHAUSTED, `That's ${REPORTS} problems reported today, the most there can be. Tell the person instead.`);
    await this.state.storage.put("reports", { day, count });
    return {};
  }

  // ---- asking

  private shown(event: Kept) {
    const [kind, id] = event.work.split(":");
    const page = { edit: "p", script: "scripts", idea: "ideas", thumbnail: "thumbnails" }[kind];
    return {
      eventId: event.id,
      name: NAME,
      timestamp: new Date(event.at).toISOString(),
      data: { what: event.what, work: event.work, text: event.text, computer: event.computer, link: `https://edit.spheceo.com/${page}/${id}?machine=${event.machine}`, ...(event.review === undefined ? {} : { review_link: event.review }), ...(event.full === undefined ? {} : { full_quality: event.full }), ...(event.working === undefined ? {} : { agent_working: event.working }), ...(event.rev === undefined ? {} : { rev: event.rev }) },
    };
  }

  /** The last thing that happened, whoever's work it was, and the cursor after it: both change with every event. */
  private async newest(): Promise<unknown> {
    const seq = await this.latest();
    const event = await this.state.storage.get<Kept>(eventKey(seq));
    return { cursor: String(seq), event: event === undefined || event.at < this.now() - KEEP_MS ? null : this.shown(event) };
  }

  /** What's new, or the first of it to happen within `waitMs`: a bot that can't be woken asks once and is held. */
  private async pollOrWait(connection: string, given: Record<string, unknown>): Promise<unknown> {
    const wait = typeof given.waitMs === "number" && given.waitMs > 0 ? Math.min(WAIT_MS, given.waitMs) : 0;
    let over = wait === 0;
    let heard = () => {};
    const listen = () => heard();
    this.waiting.add(listen);
    const timer = setTimeout(() => {
      over = true;
      heard();
    }, wait);
    try {
      for (;;) {
        // Listening before it looks: what's told while it reads isn't missed.
        const next = new Promise<void>((resolve) => (heard = resolve));
        const answer = await this.poll(connection, given);
        if (over || answer.events.length > 0) return answer;
        await next;
      }
    } finally {
      clearTimeout(timer);
      this.waiting.delete(listen);
    }
  }

  private async poll(connection: string, given: Record<string, unknown>) {
    const filter = filterOf(given.arguments);
    const latest = await this.latest();
    const nextPollMs = MINUTE;
    if (given.cursor === null || given.cursor === undefined) return { events: [], cursor: String(latest), truncated: false, hasMore: false, nextPollMs };
    const after = cursorOf(given.cursor);
    const most = typeof given.maxEvents === "number" && given.maxEvents >= 1 ? Math.min(100, Math.floor(given.maxEvents)) : 50;
    const oldest = typeof given.maxAgeMs === "number" && given.maxAgeMs >= 0 ? this.now() - given.maxAgeMs : 0;
    const all = await this.events();
    const first = all[0]?.seq ?? latest + 1;
    const found: Kept[] = [];
    let read = latest;
    let more = false;
    for (const event of all) {
      if (event.seq <= after || event.at < oldest || !(await this.wants(connection, filter, event))) continue;
      if (found.length === most) {
        more = true;
        break;
      }
      found.push(event);
      read = event.seq;
    }
    return { events: found.map((one) => this.shown(one)), cursor: String(more ? read : latest), truncated: after + 1 < first && after < latest, hasMore: more, nextPollMs: more ? 0 : nextPollMs };
  }

  // ---- addresses to tell

  private async hooks(connection: string | null = null): Promise<Hook[]> {
    const all = [...(await this.state.storage.list<Hook>({ prefix: "hook:" })).values()];
    return all.filter((one) => (connection === null || one.connection === connection) && (one.until === null || one.until > this.now()));
  }

  private async room(connection: string): Promise<void> {
    if ((await this.hooks(connection)).length >= HOOKS) throw new EventError(EXHAUSTED, `A bot can have ${HOOKS} subscriptions at once. End one first.`, { limit: HOOKS });
  }

  private async subscribe(connection: string, given: Record<string, unknown>): Promise<unknown> {
    const filter = filterOf(given.arguments);
    const delivery = isObject(given.delivery) ? given.delivery : {};
    if (delivery.mode !== "webhook") throw new EventError(UNSUPPORTED, "Edit delivers by webhook or poll.");
    const url = goodAddress(delivery.url);
    if (url === null) throw new EventError(INVALID, "delivery.url must be a public https address.");
    const { secret } = delivery;
    if (typeof secret !== "string" || keyOf(secret) === null) throw new EventError(INVALID, "delivery.secret must be whsec_ and the base64 of 24 to 64 bytes.");
    const { ttlMs } = given;
    if (ttlMs !== undefined && ttlMs !== null && (typeof ttlMs !== "number" || !(ttlMs > 0))) throw new EventError(INVALID, "ttlMs is a number of milliseconds, or null.");
    const after = given.cursor === null || given.cursor === undefined ? null : cursorOf(given.cursor);
    const id = `sub_${await hashed(connection, url, NAME, JSON.stringify(filter))}`;
    const before = (await this.hooks(connection)).find((one) => one.id === id);
    if (before === undefined) await this.room(connection);
    await this.prove(connection, url, secret, id);

    const { storage } = this.state;
    const now = this.now();
    const until = now + (typeof ttlMs === "number" ? Math.max(MINUTE, Math.min(LONGEST_MS, ttlMs)) : ttlMs === null ? LONGEST_MS : LIFE_MS);
    // Read again: the proof took a while.
    const held = await storage.get<Hook>(`hook:${id}`);
    const hook: Hook = {
      id,
      kind: "mcp",
      connection,
      url,
      secret,
      ...(held !== undefined && held.secret !== secret ? { old: { secret: held.secret, until: now + HOUR } } : held?.old === undefined ? {} : { old: held.old }),
      filter,
      until,
      failedSince: null,
      lastAt: held?.lastAt ?? null,
      lastError: null,
    };
    await storage.put(`hook:${id}`, hook);
    let truncated = false;
    if (before === undefined && after !== null) {
      const events = await this.events();
      truncated = after < (await this.latest()) && after + 1 < (events[0]?.seq ?? (await this.latest()) + 1);
      for (const event of events) if (event.seq > after && (await this.wants(connection, filter, event))) await this.queue(hook, event.seq);
    }
    await this.wake();
    const waiting = [...(await storage.list<Sending>({ prefix: `send:${id}:` })).values()].map((one) => one.seq);
    const cursor = waiting.length > 0 ? Math.min(...waiting) - 1 : await this.latest();
    return {
      id,
      refreshBefore: new Date(until).toISOString(),
      cursor: String(cursor),
      truncated,
      ...(before === undefined ? {} : { deliveryStatus: { active: true, lastDeliveryAt: before.lastAt === null ? null : new Date(before.lastAt).toISOString(), lastError: before.lastError } }),
    };
  }

  /** The address answers a challenge before anything is sent to it: nobody else's can be pointed at. Good for a day. */
  private async prove(connection: string, url: string, secret: string, id: string): Promise<void> {
    const key = `proved:${connection}:${await hashed(url)}`;
    const proved = await this.state.storage.get<number>(key);
    if (proved !== undefined && proved > this.now() - LIFE_MS) return;
    const challenge = random();
    const answer = await this.post(url, { type: "verification", challenge }, `msg_verification_${random()}`, id, [secret]);
    if (typeof answer === "string") throw new EventError(CALLBACK, "The callback address couldn't be reached.", { reason: answer });
    const said = await answer.text().catch(() => "");
    let echoed: unknown = null;
    try {
      const body: unknown = JSON.parse(said);
      echoed = isObject(body) ? body.challenge : null;
    } catch {
      echoed = null;
    }
    if (typeof echoed !== "string" || !(await same(echoed, challenge))) throw new EventError(CALLBACK, "The callback address didn't echo the challenge.", { reason: "challenge_failed" });
    await this.state.storage.put(key, this.now());
  }

  private async unsubscribe(connection: string, given: Record<string, unknown>): Promise<unknown> {
    const url = goodAddress(isObject(given.delivery) ? given.delivery.url : given.url);
    if (url === null) throw new EventError(INVALID, "delivery.url must be the subscription's address.");
    await this.drop(`sub_${await hashed(connection, url, NAME, JSON.stringify(filterOf(given.arguments)))}`);
    return {};
  }

  private async hook(connection: string, given: Record<string, unknown>): Promise<unknown> {
    const url = goodAddress(given.url);
    if (url === null) throw new EventError(INVALID, "url must be a public https address.");
    const secret = typeof given.key === "string" ? given.key.trim() : "";
    if (secret.length > 1_000 || /[^!-~]/u.test(secret)) throw new EventError(INVALID, "key is the webhook's bearer key.");
    const id = `hook_${await hashed(connection, url)}`;
    const filter = filterOf(given.arguments);
    if (!(await this.hooks(connection)).some((one) => one.id === id)) await this.room(connection);
    // Tried now, with the key: set up wrong, it would only ever be silent.
    const hello = { source: "Edit", event: NAME, id: `test_${random()}`, at: new Date(this.now()).toISOString(), what: "test", work: null, text: "This is a test: Edit is connected and will POST here when something happens. Nothing to do.", computer: null, link: "https://edit.spheceo.com" };
    const answer = await this.post(url, hello, hello.id, id, [], secret);
    if (secret === "" && answer === "http_4xx") return { needs_key: true };
    if (typeof answer === "string") throw new EventError(CALLBACK, `Nothing was set up: Edit's test message to that address ${REFUSALS[answer] ?? "wasn't taken"}. Check the webhook's address and key, then try again.`, { reason: answer });
    await this.state.storage.put(`hook:${id}`, { id, kind: "bearer", connection, url, secret, filter, until: null, failedSince: null, lastAt: this.now(), lastError: null } satisfies Hook);
    return {};
  }

  private async unhook(connection: string, url: string | null): Promise<unknown> {
    const good = url === null ? null : goodAddress(url);
    const found = (await this.hooks(connection)).filter((one) => one.kind === "bearer" && (url === null || one.url === good));
    for (const one of found) await this.drop(one.id);
    return { stopped: found.length };
  }

  private async drop(id: string): Promise<void> {
    const { storage } = this.state;
    await storage.delete(`hook:${id}`);
    for (const key of (await storage.list({ prefix: `send:${id}:` })).keys()) await storage.delete(key);
  }

  // ---- telling them

  private async queue(hook: Hook, seq: number): Promise<void> {
    const sending: Sending = { id: `msg_${random()}`, hook: hook.id, seq, tries: 0, due: this.now() };
    await this.state.storage.put(`send:${hook.id}:${seq}`, sending);
  }

  /** The answer, when it's a 2xx; else what kind of failure it was (the Events spec's words). */
  private async post(url: string, body: unknown, id: string, subscription: string, secrets: string[], bearer: string | null = null): Promise<Response | string> {
    const text = JSON.stringify(body);
    const seconds = Math.floor(this.now() / 1000);
    const headers: Record<string, string> = { "content-type": "application/json", "user-agent": "Edit-Webhooks/1.0" };
    if (bearer === null) {
      headers["webhook-id"] = id;
      headers["webhook-timestamp"] = String(seconds);
      headers["webhook-signature"] = (await Promise.all(secrets.map((secret) => signature(secret, id, seconds, text)))).join(" ");
      headers["x-mcp-subscription-id"] = subscription;
    } else if (bearer !== "") headers.authorization = `Bearer ${bearer}`;
    try {
      const answer = await this.fetcher(url, { method: "POST", headers, body: text, redirect: "manual", signal: AbortSignal.timeout(SEND_MS) });
      if (answer.ok) return answer;
      if (answer.status === 410 || answer.status === 413) return `gone_${answer.status}`;
      return answer.status >= 500 ? "http_5xx" : "http_4xx";
    } catch (error) {
      return error instanceof Error && error.name === "TimeoutError" ? "timeout" : "connection_refused";
    }
  }

  /** Whether the bot is still connected, as the accounts site has it; null when it can't say now. */
  private async still(connection: string): Promise<boolean | null> {
    const known = this.connected.get(connection);
    if (known !== undefined && known.at > this.now() - CONNECTED_MS) return known.yes;
    try {
      const answer = await this.fetcher(`${issuer(this.env)}/app/connected`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ connection }), signal: AbortSignal.timeout(SEND_MS) });
      const said: unknown = answer.ok ? await answer.json() : null;
      if (!isObject(said) || typeof said.connected !== "boolean") return null;
      this.connected.set(connection, { at: this.now(), yes: said.connected });
      return said.connected;
    } catch {
      return null;
    }
  }

  private async forget(connection: string): Promise<void> {
    const { storage } = this.state;
    for (const hook of (await storage.list<Hook>({ prefix: "hook:" })).values()) if (hook.connection === connection) await this.drop(hook.id);
    for (const key of (await storage.list({ prefix: `proved:${connection}:` })).keys()) await storage.delete(key);
    await storage.delete(`mine:${connection}`);
  }

  private async send(sending: Sending): Promise<void> {
    const { storage } = this.state;
    const key = `send:${sending.hook}:${sending.seq}`;
    const [hook, event] = [await storage.get<Hook>(`hook:${sending.hook}`), await storage.get<Kept>(eventKey(sending.seq))];
    if (hook === undefined || event === undefined || (hook.until !== null && hook.until <= this.now())) {
      await storage.delete(key);
      return;
    }
    const still = await this.still(hook.connection);
    if (still === false) return this.forget(hook.connection);
    if (still === null) {
      await storage.put(key, { ...sending, due: this.now() + MINUTE });
      return;
    }
    const shown = this.shown(event);
    const secrets = [hook.secret, ...(hook.old !== undefined && hook.old.until > this.now() ? [hook.old.secret] : [])];
    const body = hook.kind === "mcp" ? { ...shown, cursor: String(event.seq) } : { source: "Edit", event: shown.name, id: shown.eventId, at: shown.timestamp, ...shown.data };
    const answer = await this.post(hook.url, body, sending.id, hook.id, secrets, hook.kind === "bearer" ? hook.secret : null);
    // It may have been ended or renewed while the address answered.
    const held = await storage.get<Hook>(`hook:${hook.id}`);
    if (held === undefined) return;
    if (typeof answer !== "string") {
      await storage.delete(key);
      await storage.put(`hook:${hook.id}`, { ...held, lastAt: this.now(), lastError: null, failedSince: null });
      return;
    }
    const failedSince = held.failedSince ?? this.now();
    if (failedSince < this.now() - DEAD_MS) return this.drop(hook.id);
    await storage.put(`hook:${hook.id}`, { ...held, failedSince, lastError: answer.startsWith("gone_") ? "http_4xx" : answer });
    if (answer.startsWith("gone_") || sending.tries >= TRIES.length) await storage.delete(key);
    else await storage.put(key, { ...sending, tries: sending.tries + 1, due: this.now() + TRIES[sending.tries] });
  }

  /** A computer that went offline with a bot's work going on it is said once; back online, it's watched again. */
  private async watch(): Promise<void> {
    const { storage } = this.state;
    const open = [...(await storage.list<Open>({ prefix: "open:" })).values()];
    for (const one of open) if (one.since < this.now() - OPEN_MS) await storage.delete(`open:${one.work}`);
    const sub = await storage.get<string>("sub");
    const watched = open.filter((one) => one.since >= this.now() - OPEN_MS);
    if (watched.length === 0 || sub === undefined || this.env.DEVICES === undefined) return;
    let devices: Listed[];
    try {
      const answer = await this.env.DEVICES.get(this.env.DEVICES.idFromName(sub)).fetch(new Request("https://devices/list", { headers: { "x-edit-sub": sub } }));
      devices = ((await answer.json()) as { devices?: Listed[] }).devices ?? [];
    } catch {
      return;
    }
    for (const one of watched) {
      const online = devices.find((device) => device.machine === one.machine)?.online;
      const held = await storage.get<Open>(`open:${one.work}`);
      if (online === null || held === undefined) continue;
      const missed = online === true ? 0 : held.missed + 1;
      if (missed !== held.missed) await storage.put(`open:${one.work}`, { ...held, missed });
      if (missed === 2) await this.tell({ id: `offline:${one.work}:${this.now()}`, what: "offline", work: one.work, text: `${one.computer} went offline in the middle of this. It carries on when Edit is open there again.`, at: this.now(), machine: one.machine, computer: one.computer });
    }
  }

  /** The alarm at the next thing due: a delivery, or a look at the computers with work going. */
  private async wake(): Promise<void> {
    const { storage } = this.state;
    const due = [...(await storage.list<Sending>({ prefix: "send:" })).values()].map((one) => one.due);
    if ((await storage.list({ prefix: "open:" })).size > 0) due.push(Math.max(this.now(), ((await storage.get<number>("watched")) ?? this.now()) + WATCH_MS));
    if (due.length === 0) return;
    const next = Math.min(...due);
    const set = await storage.getAlarm();
    if (set === null || set > next) await storage.setAlarm(next);
  }

  async alarm(): Promise<void> {
    const { storage } = this.state;
    const now = this.now();
    const ticket = await storage.get<Ticket>("ticket");
    if (ticket !== undefined && ticket.until <= now) await storage.delete("ticket");
    // A ticket's own object is nobody's: there's nothing else in it.
    if ((await storage.get("sub")) === undefined) return;
    if (((await storage.get<number>("watched")) ?? 0) + WATCH_MS <= now) {
      await storage.put("watched", now);
      await this.watch();
    }
    const due = [...(await storage.list<Sending>({ prefix: "send:" })).values()].filter((one) => one.due <= now).sort((a, b) => a.seq - b.seq);
    // Each address in order, addresses at once: one that hangs holds up only itself.
    const byHook = new Map<string, Sending[]>();
    for (const one of due) byHook.set(one.hook, [...(byHook.get(one.hook) ?? []), one]);
    await Promise.all(
      [...byHook.values()].map(async (all) => {
        for (const one of all.slice(0, 20)) await this.send(one);
      }),
    );
    await this.wake();
  }
}

function cursorOf(value: unknown): number {
  const cursor = typeof value === "string" && /^\d{1,12}$/u.test(value) ? Number(value) : -1;
  if (cursor < 0) throw new EventError(INVALID, "That cursor isn't one of Edit's.");
  return cursor;
}

// ---- Reaching it ----------

export async function askEvents(env: BotsEnv, sub: string, op: string, body: Record<string, unknown>): Promise<Record<string, unknown>> {
  if (env.BOTS === undefined) throw new EventError(UNSUPPORTED, "Notifications aren't set up on this server.");
  const answer = await env.BOTS.get(env.BOTS.idFromName(sub)).fetch(new Request(`https://bots/${op}`, { method: "POST", body: JSON.stringify({ ...body, sub }) }));
  const said = (await answer.json()) as Record<string, unknown>;
  if (!answer.ok) throw new EventError(typeof said.code === "number" ? said.code : INVALID, String(said.message ?? "refused"), isObject(said.data) ? said.data : undefined);
  return said;
}

// ---- A key the bot can't read ----------

/** Asks an object by its name, without saying whose it is. */
async function askNamed(env: BotsEnv, name: string, op: string, body: Record<string, unknown> = {}): Promise<Record<string, unknown>> {
  if (env.BOTS === undefined) throw new EventError(UNSUPPORTED, "Notifications aren't set up on this server.");
  return (await (await env.BOTS.get(env.BOTS.idFromName(name)).fetch(new Request(`https://bots/${op}`, { method: "POST", body: JSON.stringify(body) }))).json()) as Record<string, unknown>;
}

/** An address the key of the webhook in `wanted` can be handed to, by whoever has it. */
export async function askForKey(env: BotsEnv, site: string, sub: string, wanted: Record<string, unknown>): Promise<string> {
  const id = random() + random();
  await askNamed(env, `ticket:${id}`, "ticket_open", { ticket: { ...wanted, sub } });
  return `${site}/webhook/${id}`;
}

const escaped = (text: string) => text.replace(/[&<>"']/gu, (char) => `&#${char.charCodeAt(0)};`);

const page = (status: number, title: string, body: string) =>
  new Response(
    `<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width"><title>${escaped(title)}</title><style>body{margin:0;min-height:100vh;display:grid;place-items:center;background:#0b0b0b;color:#eee;font:16px system-ui,sans-serif}main{width:min(24rem,calc(100vw - 3rem))}h1{font-size:1.1rem;font-weight:600;margin:0 0 1rem}p{color:#aaa;overflow-wrap:anywhere}input,button{box-sizing:border-box;width:100%;font:inherit;padding:.7rem .8rem;border-radius:.6rem;border:1px solid #333;background:#161616;color:#eee}button{margin-top:.7rem;background:#eee;color:#111;border:0;font-weight:600;cursor:pointer}</style><main><h1>${escaped(title)}</h1>${body}</main></html>`,
    {
      status,
      headers: {
        "content-type": "text/html; charset=utf-8",
        "cache-control": "no-store",
        "referrer-policy": "no-referrer",
        "x-content-type-options": "nosniff",
        "content-security-policy": "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'",
      },
    },
  );

/** The key in what was posted: the text itself, a form's or JSON's `key`. */
async function keyIn(request: Request): Promise<string> {
  const text = await request.text();
  if (text.length > 4_000) return "";
  const kind = request.headers.get("content-type") ?? "";
  if (kind.includes("application/x-www-form-urlencoded")) return (new URLSearchParams(text).get("key") ?? "").trim();
  if (!kind.includes("json")) return text.trim();
  try {
    const given: unknown = JSON.parse(text);
    return isObject(given) && typeof given.key === "string" ? given.key.trim() : "";
  } catch {
    return "";
  }
}

/** `/webhook/<ticket>`: takes one webhook's key from a bot's shell or a browser. No sign-in: the address is the grant,
 * and all it can do is finish setting up the webhook its bot named. */
export async function takeKey(request: Request, url: URL, env: BotsEnv): Promise<Response> {
  const browser = (request.headers.get("accept") ?? "").includes("text/html");
  const answer = (status: number, title: string, body: Record<string, unknown>) => (browser ? page(status, title, "") : json(status, body));
  const id = /^\/webhook\/([0-9a-f]{64})$/u.exec(url.pathname)?.[1];
  const from = request.headers.get("cf-connecting-ip") ?? "unknown";
  if (env.CLOUD_BURST !== undefined && !(await env.CLOUD_BURST.limit({ key: `webhook:${from}` })).success) return json(429, { error: "Too many requests at once; try again in a minute." });
  if (request.method !== "GET" && request.method !== "POST") return json(405, { error: "POST the webhook's key here." });
  const name = `ticket:${id ?? ""}`;
  const read = id === undefined ? null : (await askNamed(env, name, request.method === "POST" ? "ticket_try" : "ticket")).ticket;
  const ticket = isObject(read) ? (read as unknown as Ticket) : null;
  const over = "This address has been used or has run out. Call notify_me again for another.";
  if (ticket === null) return answer(404, "This link has been used or has run out", { error: over });
  const field = `<form method="post"><input type="password" name="key" aria-label="Webhook key" placeholder="Webhook key" autocomplete="off" required autofocus><button>Connect</button></form>`;
  if (request.method === "GET") return page(200, "Connect a webhook to Edit", `<p>${escaped(new URL(ticket.url).hostname)}</p>${field}`);
  const key = await keyIn(request);
  if (key === "") return browser ? page(400, "That was empty", field) : json(400, { set_up: false, error: "No key arrived: is the variable set where the command ran?" });
  try {
    await askEvents(env, ticket.sub, "hook", { connection: ticket.connection, url: ticket.url, key, arguments: ticket.arguments });
  } catch (error) {
    if (!(error instanceof EventError)) throw error;
    return browser ? page(400, "That key wasn't taken", `<p>${escaped(error.message)}</p>${field}`) : json(400, { set_up: false, error: error.message });
  }
  await askNamed(env, name, "ticket_used");
  return answer(200, "Connected. You can close this.", { set_up: true, test: "delivered", now: "Edit POSTs to that webhook the moment something happens." });
}

/** `POST /v1/bots/events`: a computer of the person's saying what happened. */
export async function tellBots(request: Request, env: BotsEnv, sub: string): Promise<Response> {
  if (env.BOTS === undefined) return json(200, {});
  const given: unknown = await request.json().catch(() => null);
  if (!isObject(given)) return json(400, { error: "Send JSON." });
  const line = (value: unknown, most: number) => (typeof value === "string" ? value.slice(0, most) : "");
  const work = line(given.work, 100);
  if (!WORK.test(work)) return json(400, { error: "work is kind:id" });
  const id = line(given.id, 200);
  const machine = line(given.machine, 64);
  const computer = line(given.computer, 200);
  // A script that became an edit: `work` the edit, `of` the script.
  if (given.of !== undefined) {
    if (typeof given.of !== "string" || !WORK.test(given.of) || !/^[\w-]{8,64}$/u.test(machine)) return json(400, { error: "of is kind:id, with the machine" });
    await askEvents(env, sub, "tell", { work, of: given.of, machine, computer });
    return json(200, {});
  }
  if (id === "" || !/^[\w-]{8,64}$/u.test(machine) || !(WHATS as readonly unknown[]).includes(given.what)) return json(400, { error: "id, machine and what are required" });
  const at = typeof given.at === "number" && given.at > 0 && given.at <= Date.now() + HOUR ? given.at : Date.now();
  const review = line(given.review_link, 500);
  await askEvents(env, sub, "tell", { id, what: given.what, work, text: line(given.text, 2_000), at, machine, computer, ...(review.startsWith("https://") ? { review } : {}), ...(typeof given.full_quality === "boolean" ? { full: given.full_quality } : {}), ...(typeof given.agent_working === "boolean" ? { working: given.agent_working } : {}), ...(typeof given.rev === "number" && Number.isSafeInteger(given.rev) ? { rev: given.rev } : {}) });
  return json(200, {});
}

const named = (params: Record<string, unknown>) => {
  if (params.name !== NAME) throw new EventError(NOT_FOUND, `Edit has no event called ${String(params.name)}.`);
  return { arguments: params.arguments, cursor: params.cursor, delivery: params.delivery, ttlMs: params.ttlMs, maxAgeMs: params.maxAgeMs, maxEvents: params.maxEvents };
};

export const poll = (ctx: Ctx, params: Record<string, unknown>) => askEvents(ctx.env, ctx.sub, "poll", { ...named(params), connection: ctx.bot.connection });
export const subscribe = (ctx: Ctx, params: Record<string, unknown>) => askEvents(ctx.env, ctx.sub, "subscribe", { ...named(params), connection: ctx.bot.connection });
export const unsubscribe = (ctx: Ctx, params: Record<string, unknown>) => askEvents(ctx.env, ctx.sub, "unsubscribe", { ...named(params), connection: ctx.bot.connection });
