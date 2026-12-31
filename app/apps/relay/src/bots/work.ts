// The four kinds of work a bot starts and follows in Edit (an edit, a script, an idea, a thumbnail), each answered the
// same way whatever Edit keeps underneath. Named `kind:id`; a link into Edit is taken too.

import { isCard } from "@edit/types/cards";
import { quietImport } from "@edit/types/script";
import { ask, computersOf, forNew, Missing, noneOnline, onlineOf, pick, reach, Refused, slug, type Ctx, type Row } from "./computers";
import { livePortCtx } from "../db/port-kit";
import { answerOf } from "../db/ports";
import type { Listed } from "../devices";
import { isObject } from "../http";

export type Kind = "edit" | "script" | "idea" | "thumbnail";
export interface Work {
  kind: Kind;
  id: string;
}

const PAGES: Record<string, Kind> = { p: "edit", scripts: "script", ideas: "idea", thumbnails: "thumbnail" };
const ID = /^[A-Za-z0-9_-]{3,80}$/u;

export function workOf(given: string): Work {
  const text = given.trim();
  const page = /^https:\/\/edit\.spheceo\.com\/(p|scripts|ideas|thumbnails)\/([^/?#]+)/u.exec(text);
  const named = page ? { kind: PAGES[page[1]], id: page[2] } : { kind: text.slice(0, Math.max(0, text.indexOf(":"))), id: text.slice(text.indexOf(":") + 1) };
  if (!["edit", "script", "idea", "thumbnail"].includes(named.kind) || !ID.test(named.id)) throw new Refused(`"${given}" isn't a piece of work in Edit. Use one from list_work or start_work, like edit:p123.`);
  return named as Work;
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

/** What a computer says of a work, evened out. `running`: its agent's on it there, or its import, export or share is. */
export interface Seen {
  computer: Listed;
  row: Row;
  running: boolean;
  holds: boolean;
}

/** An idea's or thumbnail's document in the page's answer. */
export const doc = (work: Work, row: Row): Row => (work.kind === "thumbnail" ? inner(row, "thumb") : inner(row, "idea")) ?? row;

// Current scripts say processing. Earlier builds also report importing or queued.
const importingScript = (stage: string | null) => stage === "processing" || stage === "importing" || stage === "queued";

function seenOf(work: Work, computer: Listed, row: Row): Seen {
  if (work.kind === "edit") {
    const agent = inner(row, "agent");
    const importing = ["done", "failed", null].includes(text(inner(row, "import"), "state")) === false;
    return { computer, row, running: agent?.running === true || importing || inner(row, "export") !== null || text(row, "share") !== null, holds: inner(row, "lock")?.here === true };
  }
  if (work.kind === "script") {
    const stage = text(row, "status");
    return { computer, row, running: inner(row, "sharing") !== null || stage === "writing" || (importingScript(stage) && !row.stoppedAt), holds: true };
  }
  const run = inner(doc(work, row), "run");
  // The run's holder is a computer's name: the one it's going on is the one whose step it is.
  return { computer, row, running: text(run, "state") === "running" && (text(run, "holder") ?? "").includes(computer.name), holds: false };
}

// Sharing runs on one computer. The other copies can still be ready and have no
// link. Prefer new work, then a local preview, and never let network speed break ties.
function scriptOrder(a: Seen, b: Seen): number {
  const number = (value: unknown) => typeof value === "number" ? value : 0;
  const latest = (row: Row) => Math.max(number(row.updatedAt), number(inner(row, "review")?.sharedAt), number(inner(row, "sharing")?.startedAt), number(inner(row, "shareFailed")?.at));
  return number(b.row.revision) - number(a.row.revision)
    || latest(b.row) - latest(a.row)
    || Number(!!b.row.proxyPath) - Number(!!a.row.proxyPath)
    || a.computer.machine.localeCompare(b.computer.machine);
}

/** One of the person's computers a work is on, that can't say how it's going. */
export interface Away {
  computer: Listed;
  why: string;
}

/** Who has an edit open, by the cloud's own lock on it. `undefined`: the cloud can't say now. */
async function holderOf(ctx: Ctx, work: Work, seen: Seen | undefined): Promise<string | null | undefined> {
  if (work.kind !== "edit") return undefined;
  const lock = inner(seen?.row, "lock");
  if (lock !== null) return lock.here === true ? null : text(lock, "holder");
  const project = await cloudSays(ctx, "edit:getProject", { projectId: work.id });
  if (project === undefined) return undefined;
  const held = isObject(project) ? inner(project, "lock") : null;
  // Kept as "name #folder".
  return held !== null && Number(held.until) > ctx.now() ? (text(held, "holder") ?? "").replace(/ #[a-z0-9]{8,32}$/u, "") : null;
}

/**
 * Where a work is: what the computer it's on says of it, and `away` when that computer can't be asked. Another's old
 * copy of an edit is never passed off as how it's going (#242): the cloud's lock says whose it is.
 */
export async function where(ctx: Ctx, work: Work, named: string | null): Promise<{ seen: Seen | null; away: Away | null }> {
  const all = await computersOf(ctx);
  const online = all.filter((one) => one.online !== false);
  if (online.length === 0) throw noneOnline(all);
  const asked = named === null ? online : [pick(named, online)];
  const silent: Away[] = [];
  const found: Seen[] = [];
  let refused: Refused | null = null;
  let missing = false;
  await Promise.all(
    asked.map(async (computer) => {
      try {
        found.push(seenOf(work, computer, await ask(ctx, computer, "GET", pathOf(work), undefined, 20_000)));
      } catch (error) {
        if (!(error instanceof Refused)) throw error;
        if (error instanceof Missing && error.status === 404) missing = true;
        else {
          refused ??= error;
          silent.push({ computer, why: error.message });
        }
      }
    }),
  );
  const seen = found.sort((a, b) =>
    Number(b.running) - Number(a.running)
    || Number(b.holds) - Number(a.holds)
    || (work.kind === "script" ? scriptOrder(a, b) : 0)
  ).at(0);
  if (named === null && !(seen?.running === true || seen?.holds === true) && (work.kind === "edit" || work.kind === "script")) {
    const holder = await holderOf(ctx, work, seen);
    if (typeof holder === "string") {
      const away = silent.find((one) => slug(one.computer.name) === slug(holder));
      if (away !== undefined) return { seen: seen ?? null, away };
      const off = all.find((one) => one.online === false && slug(one.name) === slug(holder));
      if (off !== undefined) return { seen: seen ?? null, away: { computer: off, why: `${off.name} is offline.` } };
    } else if (holder === undefined && seen === undefined && silent.length > 0) return { seen: null, away: silent[0] };
  }
  // Not having it is an answer; being kept from it is what the bot hears.
  if (seen === undefined && refused !== null && !missing) throw refused;
  return { seen: seen ?? null, away: null };
}

/** `where`, for what needs the computer itself. `null`: it's on none that's online (an edit or script in the cloud). */
export async function find(ctx: Ctx, work: Work, named: string | null): Promise<Seen | null> {
  const { seen, away } = await where(ctx, work, named);
  if (away !== null) throw new Refused(`${nameOf(work)} is on ${away.computer.name}, which can't be asked now: ${away.why} Nothing was changed. Try again in a few minutes.`);
  return seen;
}

/** The computer a work is on, brought from the cloud to the freest one (or the one named) when it's on none. */
export async function bring(ctx: Ctx, work: Work, named: string | null): Promise<Seen> {
  const seen = await find(ctx, work, named);
  if (seen !== null) return seen;
  const computer = await forNew(ctx, named);
  if (work.kind === "edit") await ask(ctx, computer, "POST", `/api/projects/${work.id}/cloud/take`, {});
  else if (work.kind === "script") await ask(ctx, computer, "POST", "/api/host/scripts/pull", { ref: work.id });
  else throw new Refused(`${nameOf(work)} isn't in Edit any more.`);
  return seenOf(work, computer, await ask(ctx, computer, "GET", pathOf(work)));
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
    note: "It's on that computer, so how it's going isn't known now: it may well still be working. Ask again in a few minutes before you count it as idle or done.",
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
