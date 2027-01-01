// The four kinds of work a bot starts and follows in Edit (an edit, a script, an idea, a thumbnail), each answered the
// same way whatever Edit keeps underneath. Named `kind:id`; a link into Edit is taken too.

import { isCard } from "@edit/types/cards";
import { quietImport } from "@edit/types/script";
import { ask, computersOf, forNew, Missing, noneOnline, onlineOf, pick, reach, Refused, slug, type Ctx, type Row } from "./computers";
import { askEvents, EventError, type Placed } from "./events";
import { livePortCtx } from "../db/port-kit";
import { answerOf } from "../db/ports";
import type { Listed } from "../devices";
import { isObject } from "../http";

export type Kind = "edit" | "script" | "idea" | "thumbnail";
export interface Work {
  kind: Kind;
  id: string;
  /** The computer its link named. */
  machine?: string;
}

const PAGES: Record<string, Kind> = { p: "edit", scripts: "script", ideas: "idea", thumbnails: "thumbnail" };
const ID = /^[A-Za-z0-9_-]{3,80}$/u;

export function workOf(given: string): Work {
  const text = given.trim();
  const page = /^https:\/\/edit\.spheceo\.com\/(p|scripts|ideas|thumbnails)\/([^/?#]+)/u.exec(text);
  const named = page ? { kind: PAGES[page[1]], id: page[2] } : { kind: text.slice(0, Math.max(0, text.indexOf(":"))), id: text.slice(text.indexOf(":") + 1) };
  if (!["edit", "script", "idea", "thumbnail"].includes(named.kind) || !ID.test(named.id)) throw new Refused(`"${given}" isn't a piece of work in Edit. Use one from list_work or start_work, like edit:p123.`);
  const machine = page ? /[?&]machine=([^&#]+)/u.exec(text)?.[1] : undefined;
  return { ...named, ...(machine === undefined ? {} : { machine }) } as Work;
}

export const nameOf = (work: Work) => `${work.kind}:${work.id}`;

export function linkOf(work: Work, computer?: Listed): string {
  const page = Object.keys(PAGES).find((key) => PAGES[key] === work.kind);
  return `https://edit.spheceo.com/${page}/${work.id}${computer ? `?machine=${computer.machine}` : ""}`;
}

export const text = (row: Row | null | undefined, key: string): string | null => {
  const value = row?.[key];
  return typeof value === "string" && value !== "" ? value : null;
};
export const rows = (value: unknown): Row[] => (Array.isArray(value) ? value.filter(isObject) : []);
export const inner = (row: Row | null | undefined, key: string): Row | null => (isObject(row?.[key]) ? (row[key] as Row) : null);

/** A work's own page on a computer. */
export function pathOf(work: Work): string {
  if (work.kind === "edit") return `/api/host/projects/${work.id}/state`;
  if (work.kind === "script") return `/api/script/scripts/${work.id}`;
  return `/api/${work.kind === "idea" ? "ideas" : "thumbnails"}/${work.id}`;
}

/** What a computer says of a work, evened out. */
export interface Seen {
  computer: Listed;
  row: Row;
  /** Its agent's on it there, or its import, export or share is. */
  running: boolean;
  /** That computer has its lock. */
  holds: boolean;
  /** Put down there to be taken up there again: paused, or with messages its agent hasn't read. */
  kept: boolean;
}

export const isPaused = (seen: Seen) => inner(seen.row, "agent")?.paused === true;

/** An idea's or thumbnail's document in the page's answer. */
export const doc = (work: Work, row: Row): Row => (work.kind === "thumbnail" ? inner(row, "thumb") : inner(row, "idea")) ?? row;

// Current scripts say processing. Earlier builds also report importing or queued.
const importingScript = (stage: string | null) => stage === "processing" || stage === "importing" || stage === "queued";

function seenOf(work: Work, computer: Listed, row: Row): Seen {
  if (work.kind === "edit") {
    const agent = inner(row, "agent");
    const importing = ["done", "failed", null].includes(text(inner(row, "import"), "state")) === false;
    return {
      computer,
      row,
      running: agent?.running === true || importing || inner(row, "export") !== null || text(row, "share") !== null,
      holds: inner(row, "lock")?.here === true,
      kept: agent?.paused === true || Number(agent?.queued) > 0 || inner(agent, "first") !== null,
    };
  }
  if (work.kind === "script") {
    const stage = text(row, "status");
    return { computer, row, running: inner(row, "sharing") !== null || stage === "writing" || (importingScript(stage) && !row.stoppedAt), holds: false, kept: false };
  }
  // The run's holder is a computer's name, kept once it's over: the one it's going on is the one whose step it is.
  const run = inner(doc(work, row), "run");
  const here = slug(text(run, "holder") ?? "") === slug(computer.name);
  return { computer, row, running: here && text(run, "state") === "running", holds: here, kept: false };
}

// Sharing runs on one computer. The other copies can still be ready and have no
// link. Prefer the newest work.
function scriptOrder(a: Seen, b: Seen): number {
  const number = (value: unknown) => typeof value === "number" ? value : 0;
  const latest = (row: Row) => Math.max(number(row.updatedAt), number(inner(row, "review")?.sharedAt), number(inner(row, "sharing")?.startedAt), number(inner(row, "shareFailed")?.at));
  return number(b.row.revision) - number(a.row.revision) || latest(b.row) - latest(a.row);
}

/** The person's computer a work is on, when it can't be asked. */
export interface Away {
  computer: Listed;
  why: string;
  /** It may be at work on it now: it has the lock, or nobody can say. Otherwise what it did is saved in the cloud. */
  live: boolean;
}

/** Where a work is (`where`). */
export interface Where {
  seen: Seen | null;
  away: Away | null;
  /** The computer it's on by the cloud's word, when it's one of the person's. */
  home: Listed | null;
  /** Every computer an edit's agent is paused on. */
  paused: Seen[];
}

const nameIn = (holder: string) => holder.replace(/ #[a-z0-9]{8,32}$/u, ""); // Kept as "name #folder".

/**
 * The name or id of the computer a work is on when none is at work on it: the lock's holder, else whoever saved it
 * last, else (later than that save) where a bot had it put. Every computer that ever opened an edit keeps a copy, so
 * having one says nothing (#333). `undefined`: the cloud can't say now.
 */
async function homeOf(ctx: Ctx, work: Work, found: Seen[]): Promise<{ on: string | null; live: boolean } | undefined> {
  for (const one of found) {
    const holder = text(inner(one.row, "lock"), "holder");
    if (holder !== null) return { on: holder, live: true };
  }
  const [cloud, placed] = await Promise.all([
    work.kind === "edit" ? cloudSays(ctx, "edit:getProject", { projectId: work.id }) : cloudSays(ctx, "scripts:getScript", { scriptId: work.id }),
    placedOn(ctx).then((all) => all[nameOf(work)]),
  ]);
  const row = isObject(cloud) ? cloud : null;
  const lock = inner(row, "lock");
  if (lock !== null && Number(lock.until) > ctx.now()) return { on: nameIn(text(lock, "holder") ?? ""), live: true };
  if (placed !== undefined && placed.at >= (Number(row?.updatedAt) || 0)) return { on: placed.machine, live: false };
  return cloud === undefined ? undefined : { on: nameIn(text(row, "updatedBy") ?? "") || null, live: false };
}

/** Where bots last had each work put. Only a tie-breaker, so none when it can't be read. */
export const placedOn = (ctx: Ctx) =>
  askEvents(ctx.env, ctx.sub, "placed", {}).catch((error: unknown) => {
    if (error instanceof EventError) return {};
    throw error;
  }) as Promise<Record<string, Placed>>;

/**
 * Where a work is, and `away` when that computer can't be asked. Work stays on its computer until someone moves it:
 * another's old copy is never passed off as how it's going (#242), nor worked on instead (#333). `named`, and a link's
 * own computer, is taken where the work really is there; naming any other is refused, as only move_work moves it.
 */
export async function where(ctx: Ctx, work: Work, named: string | null): Promise<Where> {
  const all = await computersOf(ctx);
  const online = all.filter((one) => one.online !== false);
  if (online.length === 0) throw noneOnline(all);
  const wanted = named === null ? null : pick(named, all);
  const silent: Away[] = [];
  const found: Seen[] = [];
  let refused: Refused | null = null;
  let missing = false;
  await Promise.all(
    online.map(async (computer) => {
      try {
        found.push(seenOf(work, computer, await ask(ctx, computer, "GET", pathOf(work), undefined, 20_000)));
      } catch (error) {
        if (!(error instanceof Refused)) throw error;
        if (error instanceof Missing && error.status === 404) missing = true;
        else {
          refused ??= error;
          silent.push({ computer, why: error.message, live: false });
        }
      }
    }),
  );
  const placeable = work.kind === "edit" || work.kind === "script";
  const busy = (one: Seen | undefined) => one !== undefined && (one.running || one.holds);
  const said = placeable && !found.some(busy) ? await homeOf(ctx, work, found) : null;
  const on = said?.on ?? null;
  const called = on === null ? [] : all.filter((one) => one.machine === on || slug(one.name) === slug(on));
  const home = called.find((one) => found.some((seen) => seen.computer.machine === one.machine)) ?? called.at(0) ?? null;
  const at = (computer: Listed | null | undefined) => (one: Seen) => Number(one.computer.machine === computer?.machine);
  const isHome = at(home);
  const isLinked = at(all.find((one) => one.machine === work.machine));
  const seen = found.sort((a, b) =>
    Number(b.running) - Number(a.running)
    || Number(b.holds) - Number(a.holds)
    || Number(b.kept) * isLinked(b) - Number(a.kept) * isLinked(a)
    || (work.kind === "script" ? scriptOrder(a, b) : 0)
    || isHome(b) - isHome(a)
    || Number(b.kept) - Number(a.kept)
    || Number(!!b.row.proxyPath) - Number(!!a.row.proxyPath)
    || a.computer.machine.localeCompare(b.computer.machine)
  ).at(0);
  const paused = found.filter(isPaused);
  let away: Away | null = null;
  if (placeable && !busy(seen) && !(seen?.kept === true && isLinked(seen) === 1)) {
    const quiet = silent.find((one) => one.computer.machine === home?.machine);
    if (quiet !== undefined) away = { ...quiet, live: said?.live === true };
    else if (home?.online === false) away = { computer: home, why: `${home.name} is offline.`, live: said?.live === true };
    else if (said === undefined && seen === undefined && silent.length > 0) away = { ...silent[0], live: true };
  }
  if (wanted !== null) {
    const own = found.find((one) => one.computer.machine === wanted.machine);
    // Work put down on two computers is taken up on the one that's named.
    if (own !== undefined && (own.running || own.holds || own.kept)) return { seen: own, away: null, home, paused };
    const sure = away?.computer ?? (seen !== undefined && placeable && (busy(seen) || seen.kept || isHome(seen) === 1) ? seen.computer : null);
    if (sure !== null && sure.machine !== wanted.machine) throw new Refused(`${nameOf(work)} is on ${sure.name}, not ${wanted.name}. Nothing was changed. Leave out computer to use it where it is; only if the person wants it on ${wanted.name}, move it there with move_work.`);
    if (own !== undefined || away !== null) return { seen: own ?? null, away, home, paused };
    const why = silent.find((one) => one.computer.machine === wanted.machine)?.why ?? (wanted.online === false ? `${wanted.name} is offline. Open Edit there, or leave out computer.` : null);
    if (why !== null) throw new Refused(why);
    return { seen: null, away: null, home: wanted, paused };
  }
  // Not having it is an answer; being kept from it is what the bot hears.
  if (seen === undefined && away === null && refused !== null && !missing) throw refused;
  return { seen: seen ?? null, away, home, paused };
}

const gone = (work: Work, away: Away) =>
  new Refused(
    `${nameOf(work)} is on ${away.computer.name}, which can't be asked now: ${away.why} Nothing was changed. ${away.live ? "Try again in a few minutes." : "It waits there as it was left, until Edit is open on it again. Only if the person wants it carried on without that computer, move_work brings what it saved to another."}`,
  );

/** `where`, for what needs the computer itself. `seen` is null when it's on none of them (only in the cloud). */
export async function find(ctx: Ctx, work: Work, named: string | null): Promise<Where> {
  const at = await where(ctx, work, named);
  if (at.away !== null) throw gone(work, at.away);
  return at;
}

/** The newest of an edit or script that the cloud has, on `computer`. */
export async function fetched(ctx: Ctx, work: Work, computer: Listed): Promise<Seen> {
  if (work.kind === "edit") await ask(ctx, computer, "POST", `/api/projects/${work.id}/cloud/take`, {});
  else if (work.kind === "script") await ask(ctx, computer, "POST", "/api/host/scripts/pull", { ref: work.id });
  else throw new Refused(`${nameOf(work)} isn't in Edit any more.`);
  return seenOf(work, computer, await ask(ctx, computer, "GET", pathOf(work)));
}

/** The computer a work is on, to work on it there. On none, it's brought from the cloud to the one named, or the freest. */
export async function bring(ctx: Ctx, work: Work, named: string | null): Promise<Seen> {
  const { seen, home } = await find(ctx, work, named);
  return seen ?? fetched(ctx, work, home ?? (await forNew(ctx, null)));
}

/** A work to look at, which changes nothing: when its computer is off, what it saved, read on another and said to be. */
export async function view(ctx: Ctx, work: Work): Promise<Seen> {
  const { seen, away, home } = await where(ctx, work, null);
  if (away === null) return seen ?? fetched(ctx, work, home ?? (await forNew(ctx, null)));
  if (away.live) throw gone(work, away);
  ctx.notes?.push(`${nameOf(work)} is on ${away.computer.name}, which can't be asked now: ${away.why} This is what it last saved to the cloud.`);
  return work.kind === "script" && seen !== null ? seen : fetched(ctx, work, seen?.computer ?? (await forNew(ctx, null)));
}

/** The edit a script became. */
export function editOf(script: Row): string | null {
  const id = text(inner(script, "edit"), "project") ?? text(script, "editProject");
  return id === null ? null : `edit:${id}`;
}

/**
 * The card a work is from, by its link: the one its script was started from, an edit's own, or the one an idea was sent
 * to. Any computer can say, wherever the work is: each lists the team's edits and scripts.
 */
export async function cardOf(ctx: Ctx, work: Work): Promise<string> {
  if (work.kind === "thumbnail") throw new Refused("A thumbnail has no card. Give the card's link, or find it with read_kanban.");
  const isIt = (link: string | null) => (link !== null && isCard(link) ? link : null);
  let refused: Refused | null = null;
  for (const computer of await onlineOf(ctx)) {
    try {
      let card: string | null = null;
      if (work.kind === "idea") card = isIt(text(inner(doc(work, await ask(ctx, computer, "GET", pathOf(work))), "card"), "url"));
      else {
        const scripts = rows((await ask(ctx, computer, "GET", "/api/host/scripts?all=1")).scripts);
        card = isIt(text(scripts.find((one) => (work.kind === "script" ? one.id === work.id : editOf(one) === nameOf(work)) && isIt(text(one, "trello")) !== null), "trello"));
        if (card === null && work.kind === "edit") card = isIt(text(rows((await ask(ctx, computer, "GET", "/api/host/projects")).projects).find((one) => one.id === work.id), "script_source"));
      }
      if (card !== null) return card;
    } catch (error) {
      if (!(error instanceof Refused)) throw error;
      refused ??= error;
    }
  }
  if (refused !== null) throw refused;
  throw new Refused(`${nameOf(work)} wasn't made from a card, as far as Edit knows. Find its card with read_kanban (find, with words from its name).`);
}

export const cut = (value: string, most: number) => (value.length > most ? `${value.slice(0, most)}…` : value);

/** A time as a bot reads it. */
export const when = (ms: unknown) => (typeof ms === "number" && ms > 0 ? new Date(ms).toISOString() : null);

/** One message of a work's conversation. */
export interface Said {
  who: "person" | "agent" | "edit";
  text: string;
  at: string | null;
}

/** The latest reply in a status: its start when it's long, saying where the rest is. */
const lastReply = (one: Said | null | undefined) =>
  one ? { text: cut(one.text, 2_000), at: one.at, ...(one.text.length > 2_000 ? { cut: true, rest: "read_conversation has the whole reply" } : {}) } : null;

/** The most text one read of a conversation carries, in characters. */
const MOST_READ = 60_000;

/**
 * The latest `last` messages, whole, as many as fit in one read; the newest always comes, however long. `earlier`
 * counts the ones before them (#308: replies came back cut, with nothing saying so).
 */
export function latest(all: Said[], last: number): { messages: Said[]; earlier: number } {
  let from = all.length, room = MOST_READ;
  while (from > 0 && all.length - from < last) {
    const size = all[from - 1]!.text.length;
    if (from < all.length && size > room) break;
    room -= size;
    from -= 1;
  }
  return { messages: all.slice(from), earlier: from };
}

/** What each kind of work calls the person in its conversation. */
const PERSON = ["person", "producer", "you", "user"];

function turns(value: unknown): Said[] {
  return rows(value)
    .map((one): Said => {
      const who = text(one, "who") ?? text(one, "role") ?? "";
      return { who: PERSON.includes(who) ? "person" : who === "edit" ? "edit" : "agent", text: text(one, "text") ?? "", at: when(one.at) };
    })
    .filter((one) => one.text !== "");
}

export async function conversation(ctx: Ctx, work: Work, seen: Seen): Promise<Said[]> {
  if (work.kind === "edit") {
    try {
      return turns((await ask(ctx, seen.computer, "GET", `/api/host/projects/${work.id}/chat?view=talk`)).messages);
    } catch (error) {
      // Its agent hasn't been asked anything yet.
      if (error instanceof Missing && error.status === 404) return [];
      throw error;
    }
  }
  if (work.kind === "script") {
    const answer = await askList(ctx, seen.computer, `/api/script/scripts/${work.id}/chat`);
    return turns(answer);
  }
  return turns(doc(work, seen.row).chat);
}

/** What the relay's own database says, as the person. `undefined`: it can't be read just now. */
async function cloudSays(ctx: Ctx, path: string, args: Record<string, unknown>): Promise<unknown> {
  if (ctx.env.DB === undefined) return undefined;
  try {
    const answer = await answerOf(path, "query", livePortCtx(ctx.env.DB, ""), { ...args, caller: { sub: ctx.sub, admin: ctx.may.admin, perms: ctx.may.perms } });
    if (answer.status === "success") return answer.value;
  } catch (error) {
    console.warn(`${path} for a bot: ${error instanceof Error ? error.message : String(error)}`);
  }
  return undefined;
}

/** An edit's review: its link, and whether that has the full-quality video (`qualityOf`). */
export interface Review {
  link: string | null;
  full: Row | null;
}

/**
 * An edit's review by the cloud's record, the same whichever computer shared it and whether or not that one answers;
 * by `computer`'s word when the cloud can't be read.
 */
export async function reviewOf(ctx: Ctx, computer: Listed | null, work: Work): Promise<Review> {
  const kept = await cloudSays(ctx, "reviews:get", { app: "edit", sourceId: work.id });
  if (isObject(kept)) return { link: text(kept, "url"), full: qualityOf(ctx, kept) };
  if (kept === null || computer === null) return { link: null, full: null };
  try {
    const review = await ask(ctx, computer, "GET", `/api/projects/${work.id}/review`);
    return { link: text(review, "url") ?? text(inner(review, "review"), "url"), full: null };
  } catch (error) {
    if (error instanceof Missing) return { link: null, full: null };
    throw error;
  }
}

/** A version just published names its file's upload a moment later. */
const HANDOFF_MS = 10 * 60_000;

/**
 * Whether a review has the full-quality video to download, or only the small copy people watch: its newest version's
 * own word. Null when it has none.
 */
function qualityOf(ctx: Ctx, review: Row): Row | null {
  const [newest] = rows(review.versions).filter((one) => one.deleted !== true).sort((a, b) => Number(b.n) - Number(a.n));
  if (newest === undefined) return null;
  const meta = isObject(newest.meta) ? newest.meta : {};
  const upload = isObject(meta.fullUpload) ? meta.fullUpload : null;
  const why = text(upload, "failed");
  const put = Math.max(Number(newest.createdAt) || 0, Number(meta.replacedAt) || 0);
  const state = text(meta, "fullKey") !== null ? "ready" : why !== null ? "failed" : upload !== null || ctx.now() - put < HANDOFF_MS ? "uploading" : "none";
  const sending = state === "uploading" && typeof upload?.total === "number" && upload.total > 0 ? upload : null;
  const sent = Number(sending?.sent) || 0;
  // Its other languages' files go up on their own.
  const languages = rows(meta.languages).filter((one) => one.original !== true && text(one, "code") !== null);
  return {
    ready: state === "ready",
    state,
    version: newest.n,
    ...(typeof meta.exportRev === "number" ? { export_revision: meta.exportRev } : {}),
    ...(typeof meta.made === "string" ? { timeline: meta.made } : {}),
    // A share over a version nobody had a note on keeps its number: when tells the new video from the one before.
    shared_at: when(put),
    ...(Number(meta.replacedAt) > 0 ? { replaced_the_one_before: true } : {}),
    ...(sending ? { megabytes: Math.round(Number(sending.total) / 1e6), since: when(sending.since) } : {}),
    ...(sending && sent > 0 ? {
      sent_megabytes: Math.round(sent / 1e6),
      percent_sent: Math.min(100, Math.floor(100 * sent / Number(sending.total))),
      last_progress_at: when(sending.at),
    } : {}),
    ...(state === "failed" ? { why } : {}),
    ...(state === "none" ? { why: "Only the small copy is there. share_for_review again puts the full-quality one up." } : {}),
    ...(languages.length === 0 ? {} : { languages: Object.fromEntries(languages.map((one) => [one.code, text(one, "fullKey") !== null])) }),
  };
}

/** A route that answers a list on its own, or in a field. */
async function askList(ctx: Ctx, computer: Listed, path: string): Promise<unknown> {
  const answer = await reach(ctx, computer, "GET", path);
  const said: unknown = answer.ok ? await answer.json() : [];
  return Array.isArray(said) ? said : isObject(said) ? (said.messages ?? said.chat ?? []) : [];
}

export interface Status extends Row {
  work: string;
  state: "working" | "needs_answer" | "retrying" | "failed" | "paused" | "idle" | "completed" | "unreachable";
}

/** What's known of a work whose computer can't be asked: never that it's idle. */
export async function unreachable(ctx: Ctx, work: Work, seen: Seen | null, away: Away): Promise<Status> {
  const { link, full } = work.kind === "edit" ? await reviewOf(ctx, null, work) : { link: null, full: null };
  return {
    work: nameOf(work),
    ...(text(seen?.row, "name") === null ? {} : { name: seen?.row.name }),
    state: "unreachable",
    computer: away.computer.name,
    link: linkOf(work, away.computer),
    why: away.why,
    note: away.live || work.kind !== "edit"
      ? "It's on that computer, so how it's going isn't known now: it may well still be working. Ask again in a few minutes before you count it as idle or done."
      : "It's on that computer and waits there as it was left, paused if it was paused. It isn't on any other: carrying on without that computer takes move_work, when the person wants that.",
    ...(work.kind === "edit" ? { review_link: link } : {}),
    ...(link === null || full === null ? {} : { full_quality: full }),
  };
}

/** Read just this script's progress. The chat stays empty until its first build. */
async function scriptImport(ctx: Ctx, work: Work, computer: Listed) {
  const all = await askList(ctx, computer, "/api/script/progress");
  const one = rows(all).find(entry => entry.id === work.id);
  if (!one) return { doing: ["Importing footage"] };
  const stage = text(one, "stage") ?? "Importing footage";
  const detail = text(one, "detail");
  const percent = typeof one.percent === "number" ? one.percent : undefined;
  const at = when(one.movedAt);
  const retries_at = when(one.retryAt);
  const progress = [{ stage, percent, at, started_at: when(one.startedAt), detail }];
  const doing = [one.queued && detail ? detail : stage + (percent === undefined ? "" : " (" + percent + "%)")];
  if (retries_at) return { doing, progress, state: "retrying" as const, problems: [{ what: "import", why: detail ?? stage, retries_at }] };
  if (!one.queued && quietImport(one.movedAt, ctx.now()))
    return { doing, progress, problems: [{ what: "import", why: "No progress reported since " + at + ". Edit is still trying." }] };
  return { doing, progress };
}

/** The script page, share response and feedback tools follow the same attempt. */
export function scriptShare(row: Row) {
  const active = inner(row, "sharing");
  if (active === null) {
    const failed = inner(row, "shareFailed");
    // One computer can still remember a failure after another shared successfully.
    if (Number(inner(row, "review")?.sharedAt) > Number(failed?.at)) return null;
    const why = text(failed, "error");
    return why === null ? null : { state: "failed" as const, doing: [], problems: [{ why }] };
  }
  const stage = text(active, "stage") ?? "preparing";
  const percent = typeof active.progress === "number" ? Math.round(active.progress * 100) : undefined;
  const doing = ["Sharing for review, " + stage + (percent === undefined ? "" : " (" + percent + "%)")];
  return { state: "working" as const, doing, progress: [{ stage, percent, started_at: when(active.startedAt) }], problems: [] };
}

/** A script's footage that didn't come in, written or not: why, and when Edit tries it again or what brings it in. */
function missingFootage(row: Row): Row[] {
  return rows(row.missing).map((one) => {
    const retries_at = one.asked === true ? null : when(one.nextAt);
    return {
      what: "footage",
      why: `${text(one, "title") ?? "A recording"} didn't come in: ${text(one, "error") ?? "no reason given"}`,
      link: text(one, "url"),
      retries_at,
      ...(retries_at === null ? { fix: "Edit stopped trying by itself. send_message with its link, or another copy's, brings it in." } : {}),
    };
  });
}

/** Where a work stands: what it's doing, what it waits on, when Edit tries again, what it asks, what it last said. */
export async function status(ctx: Ctx, work: Work, seen: Seen): Promise<Status> {
  const { computer, row } = seen;
  const base = { work: nameOf(work), computer: computer.name, link: linkOf(work, computer) };
  if (work.kind === "edit") {
    const [jobs, said, { link: review, full }] = await Promise.all([ask(ctx, computer, "GET", "/api/host/jobs"), conversation(ctx, work, seen), reviewOf(ctx, computer, work)]);
    const mine = rows(jobs.jobs).filter((job) => job.project === work.id && ["running", "waiting", "queued", "failed"].includes(text(job, "state") ?? ""));
    const agent = inner(row, "agent");
    const doing = [
      ...(agent?.running === true ? [text(agent, "line") ?? "the agent is working"] : []),
      ...["import", "export"].map((key) => text(inner(row, key), "line")),
      text(row, "renders") ?? text(inner(row, "renders"), "line"),
      text(row, "share"),
      text(inner(agent, "first"), "why") === null ? null : `the first message ${text(inner(agent, "first"), "why")}`,
    ].filter((one): one is string => one !== null && one !== "imported");
    // Only a later, downloadable share supersedes failed inputs. Keep these in the
    // history, including the reason, without hiding a live retry or a new failure.
    const shared = review && full?.ready === true ? Date.parse(String(full.shared_at)) : 0;
    const problems: Row[] = [], earlier: Row[] = [];
    for (const job of mine) {
      if (job.state !== "waiting" && job.state !== "failed") continue;
      const what = text(job, "kind");
      const retries_at = when(job.retry_at);
      const past = job.state === "failed" && !retries_at && (what === "clean" || what === "import") && Number(job.updated_ms) > 0 && Number(job.updated_ms) < shared;
      (past ? earlier : problems).push({ what, state: job.state, why: text(job, "why") ?? text(job, "error") ?? text(job, "step"), retries_at });
    }
    const waiting = Array.isArray(row.waiting) ? row.waiting : [];
    const questions = rows(row.questions).map((one) => ({ id: one.id, asks: one.asks, answers: one.answers }));
    // What the agent ended its turn with; gone once it's answered (its next turn starts).
    const asks = agent?.running === true ? null : text(agent, "asks");
    let state: Status["state"];
    if (agent?.paused === true) state = "paused";
    else if (questions.length > 0 || asks !== null) state = "needs_answer";
    else if (agent?.running === true) state = "working";
    else if (problems.some((one) => one.retries_at !== null)) state = "retrying";
    else if (problems.some((one) => one.state === "failed")) state = "failed";
    else if (seen.running || doing.length || mine.some((job) => job.state === "running" || job.state === "queued")) state = "working";
    else if (shared && !problems.length && !waiting.length && !agent?.queued) state = "completed";
    else state = "idle";
    const last = said.filter((one) => one.who === "agent").at(-1);
    return { ...base, name: row.name, state, doing, ...(rows(row.progress).length === 0 ? {} : { progress: rows(row.progress).map(({ at, ...one }) => ({ ...one, at: when(at) })) }), queued_messages: agent?.queued ?? 0, problems, ...(earlier.length ? { earlier_failures: earlier } : {}), waiting_on: waiting, ...(asks === null ? {} : { asks, answer_with: "send_message" }), questions, review_link: review, ...(review === null || full === null ? {} : { full_quality: full }), last_reply: lastReply(last) };
  }
  if (work.kind === "script") {
    const stage = text(row, "status");
    const [said, importing] = await Promise.all([
      conversation(ctx, work, seen),
      seen.running && importingScript(stage) ? scriptImport(ctx, work, computer) : null,
    ]);
    const last = said.filter((one) => one.who === "agent").at(-1);
    const asks = stage === "needs_choice" ? text(inner(row, "decision"), "summary") ?? "Choose how to continue the import in Edit." : null;
    const error = text(row, "error");
    const review = inner(row, "review");
    const share = (stage === "writing" && inner(row, "sharing") === null) || importingScript(stage) ? null : scriptShare(row);
    const footage = missingFootage(row);
    const readiness = inner(row, "readiness");
    return {
      ...base,
      name: row.title,
      state: seen.running ? "working" : row.stoppedAt ? "paused" : asks ? "needs_answer" : stage === "error" || stage === "failed" || error !== null ? "failed" : footage.some((one) => one.retries_at !== null) ? "retrying" : "idle",
      stage,
      ...(asks ? { asks } : {}),
      ...(editOf(row) === null ? {} : { edit: editOf(row) }),
      doing: seen.running ? [text(row, "stage") ?? "writing"] : [],
      ...importing,
      ...share,
      problems: [...(share?.problems ?? importing?.problems ?? (error === null ? [] : [{ why: error }])), ...footage],
      ...(readiness?.state === "attention" ? { not_ready: readiness.reasons } : {}),
      review_link: text(review, "url"),
      proposals: rows(row.proposals).length,
      ...(rows(row.proposals).length === 0 ? {} : { pending_proposals: rows(row.proposals).map((one) => ({ id: one.id, before: one.before, after: one.after, at: when(one.at) })), answer_with: "answer_proposals" }),
      last_reply: lastReply(last),
    };
  }
  const page = doc(work, row);
  const run = inner(page, "run");
  const state = text(run, "state");
  const said = turns(page.chat).filter((one) => one.who === "agent").at(-1);
  return {
    ...base,
    name: work.kind === "thumbnail" ? page.title : (text(page, "main") ?? rows(page.titles)[0]?.text ?? rows(page.sources)[0]?.title),
    state: state === "running" ? "working" : state === "failed" || state === "stopped" ? "failed" : "idle",
    doing: state === "running" ? [text(run, "step") ?? "working"] : [],
    problems: state !== "running" && text(run, "error") !== null ? [{ why: text(run, "error") }] : [],
    ...(work.kind === "idea" ? { titles: rows(page.titles).map((one) => one.text), summary: text(page, "summary"), thumbnail_guide: text(page, "thumbnailGuide"), notes: text(page, "notes") } : { has_picture: inner(page, "render") !== null || rows(inner(page, "design")?.layers).length > 0 }),
    last_reply: lastReply(said),
  };
}
