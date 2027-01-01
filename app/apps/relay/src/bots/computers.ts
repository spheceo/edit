// The person's computers, as a bot's tools reach them: listed by their own `Devices` object (devices.ts), asked down
// their tunnels with the bot's own token. Everything about how busy one is comes from it live; nothing is kept.
//
// Which computer does the work: for work there is, the one it's on (work.ts `where`); for new work, the one the bot
// names, else the freest. Never a hostname in an answer: a bot is told a name and an id.

import type { BotsEnv } from "./events";
import type { Listed } from "../devices";
import { isObject, json } from "../http";

export type Send = (input: string, init: RequestInit) => Promise<Response>;

/** One tool call: who for, by which bot, and how it reaches out. */
export interface Ctx {
  env: BotsEnv;
  sub: string;
  /** What the person may do (accounts), for what's read from the relay's own database as them. */
  may: { admin: boolean; perms: string[] };
  bot: { name: string; site: string; connection: string };
  token: string;
  /** Where links into Edit and to its clips start. */
  site: string;
  send: Send;
  now: () => number;
  /** Said with the answer, beside it. */
  notes?: string[];
}

/** Said to the model as it is: what couldn't be done and what to do instead. */
export class Refused extends Error {}

export type Row = Record<string, unknown>;
export interface Live extends Row {
  machine: string;
  name: string;
  score: number;
  memory: { used: number; total: number };
}

const ZONE = "spheceo.com";
/** How long a computer has to say how it is; and to do what it's asked. */
const LOOK_MS = 8_000;
const ASK_MS = 60_000;

export async function computersOf(ctx: Ctx): Promise<Listed[]> {
  const { env, sub } = ctx;
  if (env.DEVICES === undefined) throw new Refused("Reaching computers isn't set up on this server.");
  const answer = await env.DEVICES.get(env.DEVICES.idFromName(sub)).fetch(new Request("https://devices/list", { headers: { "x-edit-sub": sub } }));
  if (!answer.ok) throw new Refused("Edit couldn't list your computers just now. Try again in a moment.");
  return ((await answer.json()) as { devices: Listed[] }).devices;
}

/** An account no computer has ever signed in to: nearly always a bot connected with another of the person's Google accounts (#307). */
export const NO_COMPUTERS =
  "The account this bot is connected with has no computers, so nothing is offline. If Edit is open on one, it's signed in there with another account. Disconnect Edit in this bot and connect it again, choosing the account Edit shows on that computer.";

/** Why nothing can be reached: none is online, or this account has none at all. */
export const noneOnline = (all: Listed[]) => new Refused(all.length === 0 ? NO_COMPUTERS : "None of your computers is online. Open Edit on one (it needs no more than that), then try again.");

/** Those a request may reach: offline ones never, one Cloudflare can't tell of tried. */
export async function onlineOf(ctx: Ctx): Promise<Listed[]> {
  const all = await computersOf(ctx);
  const online = all.filter((one) => one.online !== false);
  if (online.length === 0) throw noneOnline(all);
  return online;
}

export const slug = (text: string) => text.toLowerCase().replace(/[^a-z0-9]+/gu, "");

/** The computer `named` names: its id, its name, or the only one with that in its name. */
export function pick(named: string, all: Listed[]): Listed {
  if (all.length === 0) throw noneOnline(all);
  const exact = all.filter((one) => one.machine === named || slug(one.name) === slug(named));
  const found = exact.length > 0 ? exact : all.filter((one) => slug(named) !== "" && slug(one.name).includes(slug(named)));
  if (found.length === 1) return found[0];
  const names = all.map((one) => `${one.name} (${one.machine})`).join(", ");
  throw new Refused(found.length === 0 ? `You have no computer called ${named}. Yours: ${names || "none"}.` : `More than one computer is called ${named}. Use its id: ${names}.`);
}

/** What a computer answered, as it is; its tunnel not answering is thrown. */
export async function reach(ctx: Ctx, computer: Listed, method: string, path: string, body?: Row, wait = ASK_MS): Promise<Response> {
  let answer: Response;
  try {
    answer = await ctx.send(`https://${computer.hostname}${path}`, {
      method,
      redirect: "manual",
      headers: { authorization: `Bearer ${ctx.token}`, "x-edit-device": computer.machine, ...(body === undefined ? {} : { "content-type": "application/json" }) },
      ...(body === undefined ? {} : { body: JSON.stringify(body) }),
      signal: AbortSignal.timeout(wait),
    });
  } catch (error) {
    if (error instanceof Error && error.name === "TimeoutError") throw new Refused(`${computer.name} didn't answer in ${Math.round(wait / 1000)} seconds. It may still be doing it: check with get_status before asking again.`);
    throw new Refused(`${computer.name} can't be reached. Edit may have been closed there.`);
  }
  // Cloudflare's own answers for a tunnel with nothing behind it.
  if (answer.status === 502 || answer.status === 504 || answer.status >= 520) {
    // An Edit that's there answers these itself, in JSON.
    if (!(answer.headers.get("content-type") ?? "").includes("json")) throw new Refused(`${computer.name} can't be reached. Edit may have been closed there.`);
  }
  if (answer.status === 401) throw new Refused(`Edit on ${computer.name} needs updating before bots can use it. Update it there, or pick another computer.`);
  return answer;
}

/** The JSON a computer answered; what it refused, in its own words. */
export async function ask(ctx: Ctx, computer: Listed, method: string, path: string, body?: Row, wait = ASK_MS): Promise<Row> {
  const answer = await reach(ctx, computer, method, path, body, wait);
  const text = await answer.text();
  let said: unknown;
  try {
    said = JSON.parse(text);
  } catch {
    said = null;
  }
  if (answer.ok) return isObject(said) ? said : {};
  const why = isObject(said) && typeof said.error === "string" ? said.error : `it answered ${answer.status}`;
  if (answer.status === 403) throw new Refused(`You do not have permission: ${why}`);
  if (answer.status === 409 && isObject(said) && typeof said.review_check === "string") {
    throw new Refused(`${why}\nSharing paused. Fix these first. Only after approval of deliberate exceptions, share again with reviewed="${said.review_check}".`);
  }
  throw new Missing(why, answer.status);
}

/** A computer's refusal, with its status for those who care which. */
export class Missing extends Refused {
  constructor(
    message: string,
    readonly status: number,
  ) {
    super(message);
  }
}

export async function look(ctx: Ctx, computer: Listed): Promise<Live | string> {
  try {
    return (await ask(ctx, computer, "GET", "/api/bots/computer", undefined, LOOK_MS)) as Live;
  } catch (error) {
    if (error instanceof Refused) return error.message;
    throw error;
  }
}

/** The best for more work: the freest, and of those about as free the one with the most memory. */
export function freest<T extends { live: Live }>(all: T[]): T | undefined {
  const top = Math.max(...all.map((one) => one.live.score));
  return all.filter((one) => one.live.score >= top - 10).sort((a, b) => b.live.memory.total - a.live.memory.total || b.live.score - a.live.score)[0];
}

/** Where new work goes: the computer named, or the freest that's online. */
export async function forNew(ctx: Ctx, named: string | null, but: string | null = null): Promise<Listed> {
  if (named !== null) {
    const found = pick(named, await computersOf(ctx));
    if (found.online === false) throw new Refused(`${found.name} is offline. Open Edit there, or pick another computer.`);
    return found;
  }
  const online = (await onlineOf(ctx)).filter((one) => one.machine !== but);
  if (online.length === 0) throw new Refused("No other computer of yours is online.");
  if (online.length === 1) return online[0];
  const seen = await Promise.all(online.map(async (computer) => ({ computer, live: await look(ctx, computer) })));
  const ready = seen.filter((one): one is { computer: Listed; live: Live } => typeof one.live !== "string");
  const best = freest(ready);
  if (best === undefined) throw new Refused(seen.map((one) => one.live as string).join(" "));
  return best.computer;
}

/**
 * A clip off a computer, streamed: `/files/<computer>/<ticket>/<name>`, the ticket the only key. `<computer>` is the
 * hex of its tunnel's label (devices.ts `labelOf`), so nothing but one of Edit's own tunnels can be asked.
 */
export async function file(request: Request, url: URL, env: BotsEnv, send: Send): Promise<Response> {
  const parts = /^\/files\/([0-9a-f]{16})\/([\w-]{43})\/(clip\.(?:mp4|mp3))$/u.exec(url.pathname);
  if (parts === null || (request.method !== "GET" && request.method !== "HEAD")) return json(404, { error: "not found" });
  const [, computer, ticket, name] = parts;
  const headers = new Headers();
  for (const one of ["range", "if-range"]) {
    const value = request.headers.get(one);
    if (value !== null) headers.set(one, value);
  }
  try {
    const answer = await send(`https://${env.TUNNEL_PREFIX || "edit"}-${computer}.${ZONE}/files/${ticket}/${name}`, { method: request.method, headers, redirect: "manual" });
    if (answer.status !== 200 && answer.status !== 206 && answer.status !== 416) return json(answer.status === 404 ? 404 : 502, { error: answer.status === 404 ? "This link has expired. Ask for the clip again." : "The computer this clip is on can't be reached." });
    const given = new Headers({ "cache-control": "private, no-store", "x-content-type-options": "nosniff" });
    for (const one of ["content-type", "content-length", "content-range", "accept-ranges"]) {
      const value = answer.headers.get(one);
      if (value !== null) given.set(one, value);
    }
    return new Response(answer.body, { status: answer.status, headers: given });
  } catch {
    return json(502, { error: "The computer this clip is on can't be reached." });
  }
}

/** A clip's public link: `ticket/name` as its computer gave it. */
export function fileLink(ctx: Ctx, computer: Listed, given: string): string {
  const label = computer.hostname.split(".")[0];
  return `${ctx.site}/files/${label.slice(label.lastIndexOf("-") + 1)}/${given}`;
}
