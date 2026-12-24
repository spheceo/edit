// The four kinds of work a bot starts and follows in Edit (an edit, a script, an idea, a thumbnail), each answered the
// same way whatever Edit keeps underneath. Named `kind:id`; a link into Edit is taken too.

import { ask, forNew, Missing, onlineOf, pick, reach, Refused, Unanswered, type Ctx, type Row } from "./computers";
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

function seenOf(work: Work, computer: Listed, row: Row): Seen {
  if (work.kind === "edit") {
    const agent = inner(row, "agent");
    const importing = ["done", "failed", null].includes(text(inner(row, "import"), "state")) === false;
    return { computer, row, running: agent?.running === true || importing || inner(row, "export") !== null || text(row, "share") !== null, holds: inner(row, "lock")?.here === true };
  }
  if (work.kind === "script") return { computer, row, running: ["writing", "importing", "queued"].includes(text(row, "status") ?? ""), holds: true };
  const run = inner(doc(work, row), "run");
  // The run's holder is a computer's name: the one it's going on is the one whose step it is.
  return { computer, row, running: text(run, "state") === "running" && (text(run, "holder") ?? "").includes(computer.name), holds: false };
}

/** The computer a work is on, and what it says of it. `null`: it's on none that's online (an edit or script in the cloud). */
export const find = async (ctx: Ctx, work: Work, named: string | null): Promise<Seen | null> => (await seek(ctx, work, named)).seen;

/** `find`, with what the online computers that didn't answer said (`away`): any of them may be the one it's on. */
export async function seek(ctx: Ctx, work: Work, named: string | null): Promise<{ seen: Seen | null; away: string[] }> {
  const online = await onlineOf(ctx);
  const asked = named === null ? online : [pick(named, online)];
  const answers = await Promise.all(
    asked.map(async (computer): Promise<Seen | Refused> => {
      try {
        return seenOf(work, computer, await ask(ctx, computer, "GET", pathOf(work), undefined, 20_000));
      } catch (error) {
        if (error instanceof Refused) return error;
        throw error;
      }
    }),
  );
  const seen = answers.filter((one): one is Seen => !(one instanceof Refused));
  const away = answers.flatMap((one) => (one instanceof Unanswered ? [one.message] : []));
  if (seen.length === 0) {
    // Not having it is an answer; being kept from it, or not reached at all, is what the bot hears.
    const other = answers.find((one): one is Refused => one instanceof Refused && !(one instanceof Missing && one.status === 404));
    if (other !== undefined && !answers.some((one) => one instanceof Missing && one.status === 404)) throw other;
    return { seen: null, away };
  }
  return { seen: seen.sort((a, b) => Number(b.running) - Number(a.running) || Number(b.holds) - Number(a.holds))[0], away };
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

export const cut = (value: string, most: number) => (value.length > most ? `${value.slice(0, most)}…` : value);

/** A time as a bot reads it. */
export const when = (ms: unknown) => (typeof ms === "number" && ms > 0 ? new Date(ms).toISOString() : null);

/** One message of a work's conversation. */
export interface Said {
  who: "person" | "agent" | "edit";
  text: string;
  at: string | null;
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

/** An edit's review link, once it has one. */
export async function reviewLink(ctx: Ctx, computer: Listed, work: Work): Promise<string | null> {
  try {
    const review = await ask(ctx, computer, "GET", `/api/projects/${work.id}/review`);
    return text(review, "url") ?? text(inner(review, "review"), "url");
  } catch (error) {
    if (error instanceof Missing) return null;
    throw error;
  }
}

/** A version just published names its file's upload a moment later. */
const HANDOFF_MS = 10 * 60_000;

/**
 * An edit's review as the relay's database has it, read as the person, so it's the same whichever computer shared it:
 * its link, and whether that has the full-quality video to download or only the small copy people watch (`full`, the
 * newest version's own word). Null when there's no review, or it can't be read just now.
 */
export async function inCloud(ctx: Ctx, work: Work): Promise<{ url: string | null; full: Row } | null> {
  if (ctx.env.DB === undefined) return null;
  const caller = { sub: ctx.sub, admin: ctx.may.admin, perms: ctx.may.perms };
  let answer: Record<string, unknown>;
  try {
    answer = await answerOf("reviews:get", "query", livePortCtx(ctx.env.DB, ""), { app: "edit", sourceId: work.id, caller });
  } catch (error) {
    console.warn(`a review's full quality for a bot: ${error instanceof Error ? error.message : String(error)}`);
    return null;
  }
  if (answer.status !== "success" || !isObject(answer.value)) return null;
  const [newest] = rows(answer.value.versions).filter((one) => one.deleted !== true).sort((a, b) => Number(b.n) - Number(a.n));
  if (newest === undefined) return null;
  const meta = isObject(newest.meta) ? newest.meta : {};
  const upload = isObject(meta.fullUpload) ? meta.fullUpload : null;
  const why = text(upload, "failed");
  const put = Math.max(Number(newest.createdAt) || 0, Number(meta.replacedAt) || 0);
  const state = text(meta, "fullKey") !== null ? "ready" : why !== null ? "failed" : upload !== null || ctx.now() - put < HANDOFF_MS ? "uploading" : "none";
  // Its other languages' files go up on their own.
  const languages = rows(meta.languages).filter((one) => one.original !== true && text(one, "code") !== null);
  const full = {
    ready: state === "ready",
    state,
    version: newest.n,
    ...(state === "uploading" && typeof upload?.total === "number" && upload.total > 0 ? { megabytes: Math.round(upload.total / 1e6), since: when(upload.since) } : {}),
    ...(state === "failed" ? { why } : {}),
    ...(state === "none" ? { why: "Only the small copy is there. share_for_review again puts the full-quality one up." } : {}),
    ...(languages.length === 0 ? {} : { languages: Object.fromEntries(languages.map((one) => [one.code, text(one, "fullKey") !== null])) }),
  };
  return { url: text(answer.value, "url"), full };
}

/** A route that answers a list on its own, or in a field. */
async function askList(ctx: Ctx, computer: Listed, path: string): Promise<unknown> {
  const answer = await reach(ctx, computer, "GET", path);
  const said: unknown = answer.ok ? await answer.json() : [];
  return Array.isArray(said) ? said : isObject(said) ? (said.messages ?? said.chat ?? []) : [];
}

export interface Status extends Row {
  work: string;
  state: "working" | "needs_answer" | "retrying" | "failed" | "paused" | "idle" | "unreachable";
}

/**
 * An edit whose computer is online and didn't answer. Another computer's old copy said "idle", with no review link,
 * and bots took it as done (#242).
 */
export async function unreachable(ctx: Ctx, work: Work, seen: Seen | null, away: string[]): Promise<Row> {
  const review = work.kind === "edit" ? await inCloud(ctx, work) : null;
  return {
    work: nameOf(work),
    ...(seen === null ? {} : { name: seen.row.name }),
    state: "unreachable",
    computer: text(inner(seen?.row, "lock"), "holder"),
    why: away.join(" "),
    note: "What it's doing isn't known until its computer answers. It may well be working: ask again in a minute.",
    ...(review === null ? {} : { review_link: review.url, full_quality: review.full }),
  };
}

/** Whether `seen` is only an old copy of an edit another computer holds, or may hold (its lock couldn't be read). */
export function heldElsewhere(work: Work, seen: Seen): boolean {
  if (work.kind !== "edit" || seen.holds || seen.running) return false;
  const lock = inner(seen.row, "lock");
  return lock === null || text(lock, "holder") !== null;
}

/** Where a work stands: what it's doing, what it waits on, when Edit tries again, what it asks, what it last said. */
export async function status(ctx: Ctx, work: Work, seen: Seen): Promise<Status> {
  const { computer, row } = seen;
  const base = { work: nameOf(work), computer: computer.name, link: linkOf(work, computer) };
  if (work.kind === "edit") {
    const [jobs, said, review, full] = await Promise.all([ask(ctx, computer, "GET", "/api/host/jobs"), conversation(ctx, work, seen), reviewLink(ctx, computer, work), inCloud(ctx, work)]);
    const mine = rows(jobs.jobs).filter((job) => job.project === work.id && ["running", "waiting", "queued", "failed"].includes(text(job, "state") ?? ""));
    const agent = inner(row, "agent");
    const doing = [
      ...(agent?.running === true ? [text(agent, "line") ?? "the agent is working"] : []),
      ...["import", "export"].map((key) => text(inner(row, key), "line")),
      // The graphics being drawn, a line on its own.
      text(row, "renders"),
      text(row, "share"),
      text(inner(agent, "first"), "why") === null ? null : `the first message ${text(inner(agent, "first"), "why")}`,
    ].filter((one): one is string => one !== null && one !== "imported");
    const problems = mine
      .filter((job) => job.state === "waiting" || job.state === "failed")
      .map((job) => ({ what: text(job, "kind"), state: text(job, "state"), why: text(job, "why") ?? text(job, "error") ?? text(job, "step"), retries_at: when(job.retry_at) }));
    const waiting = Array.isArray(row.waiting) ? row.waiting : [];
    const questions = rows(row.questions).map((one) => ({ id: one.id, asks: one.asks, answers: one.answers }));
    // What the agent ended its turn with; gone once it's answered (its next turn starts).
    const asks = agent?.running === true ? null : text(agent, "asks");
    const failed = problems.some((one) => one.state === "failed" && one.retries_at === null);
    const state = agent?.paused === true ? "paused" : questions.length > 0 || asks !== null ? "needs_answer" : seen.running && agent?.running === true ? "working" : problems.some((one) => one.retries_at !== null) ? "retrying" : failed ? "failed" : seen.running || doing.length > 0 ? "working" : "idle";
    const last = said.filter((one) => one.who === "agent").at(-1);
    return { ...base, name: row.name, state, doing, queued_messages: agent?.queued ?? 0, progress: rows(row.progress), problems, waiting_on: waiting, ...(asks === null ? {} : { asks, answer_with: "send_message" }), questions, review_link: review ?? full?.url ?? null, ...(full === null ? {} : { full_quality: full.full }), last_reply: last ? { text: cut(last.text, 2_000), at: last.at } : null };
  }
  if (work.kind === "script") {
    const said = await conversation(ctx, work, seen);
    const last = said.filter((one) => one.who === "agent").at(-1);
    const stage = text(row, "status");
    const error = text(row, "error") ?? text(inner(row, "shareFailed"), "error");
    const review = inner(row, "review");
    return {
      ...base,
      name: row.title,
      state: seen.running ? "working" : stage === "failed" || error !== null ? "failed" : "idle",
      stage,
      ...(editOf(row) === null ? {} : { edit: editOf(row) }),
      doing: seen.running ? [text(row, "stage") ?? "writing"] : [],
      problems: error === null ? [] : [{ why: error }],
      review_link: text(review, "url"),
      proposals: Array.isArray(row.proposals) ? row.proposals.length : 0,
      last_reply: last ? { text: cut(last.text, 2_000), at: last.at } : null,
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
    last_reply: said ? { text: cut(said.text, 2_000), at: said.at } : null,
  };
}
