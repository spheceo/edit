// Problems filed on Edit's GitHub, github.com/spheceo/edit, which anyone can read: from a bot (the report_problem
// tool) and from `edit report` on a computer (`POST /v1/bots/report`). This relay holds the one key they need
// (GITHUB_ISSUES_TOKEN: that repository's issues and nothing else), so nobody signs in to GitHub.
//
// Being public, an issue carries what's wrong and ids, never a video's name or what it's about: links, addresses,
// emails, paths, keys and the work's own name are taken out here, whatever was written. What helps to fix it and may
// not be public (logs, the computer's state) went to the team's private store first; the issue has only its report id.
// The same problem again is a comment on its open issue.

import { isObject, json } from "../http";
import { askEvents, EventError, type BotsEnv } from "./events";
import type { Send } from "./computers";

const REPO = "https://api.github.com/repos/spheceo/edit";
const LABEL = "from Edit";

export interface Problem {
  title: string;
  what: string;
  work: string | null;
  report: string | null;
  build: string | null;
  /** Who's telling: "Grok Bot", or null for Edit itself. */
  by: string | null;
  /** Words that must not be in it: the work's name. */
  hide: string[];
}

/** `given` as anyone may read it. */
export function publicly(given: string, hide: string[]): string {
  let text = given
    .replace(/<!--[\s\S]*?-->/gu, "")
    .replace(/https:\/\/edit\.spheceo\.com\/(p|scripts|ideas|thumbnails)\/([\w-]+)[^\s)\]>"]*/gu, (_, page: string, id: string) => `${{ p: "edit", scripts: "script", ideas: "idea", thumbnails: "thumbnail" }[page]}:${id}`)
    .replace(/\b[a-z][a-z0-9+.-]*:\/\/[^\s)\]>"]+/giu, "[link]")
    .replace(/[\w.+-]+@[\w-]+\.[\w.-]+/gu, "[email]")
    .replace(/(?:\/(?:Users|home|Volumes|private|var|tmp|mnt|media|root)|~|[A-Za-z]:\\)[/\\][^\s"')\]]+/gu, "[path]")
    .replace(/\b\d{1,3}(?:\.\d{1,3}){3}\b/gu, "[address]")
    .replace(/\b(?:gh[opsu]_|github_pat_|sk-|whsec_|xox[a-z]-|eyJ)[\w.-]{10,}/gu, "[key]")
    .replace(/\b(?=[\w-]*\d)(?=[\w-]*[A-Z])(?=[\w-]*[a-z])[\w-]{32,}\b/gu, "[key]");
  for (const one of hide) if (one.trim().length >= 3) text = text.replace(new RegExp(one.trim().replace(/[.*+?^${}()|[\]\\]/gu, "\\$&"), "giu"), "[name]");
  // Nobody on GitHub is called by a report.
  return text.replace(/@(?=\w)/gu, "@​").trim();
}

const words = (title: string) => new Set(title.toLowerCase().match(/[a-z0-9']{3,}/gu) ?? []);

/** Whether two titles tell of the same thing: most of their words are the same. */
export function alike(a: string, b: string): boolean {
  const [one, two] = [words(a), words(b)];
  if (one.size === 0 || two.size === 0) return a === b;
  const both = [...one].filter((word) => two.has(word)).length;
  return both / (one.size + two.size - both) >= 0.6;
}

/** Files it, or adds it to the open issue about the same thing. Throws an `EventError` saying why it couldn't. */
export async function fileProblem(env: BotsEnv, send: Send, sub: string, problem: Problem): Promise<{ issue: string; number: number; added_to_existing: boolean }> {
  const token = env.GITHUB_ISSUES_TOKEN;
  if (!token) throw new EventError(-32603, "Problem reports aren't connected to GitHub yet. Tell the person what went wrong instead.");
  const title = publicly(problem.title, problem.hide).replace(/\s+/gu, " ").slice(0, 120);
  if (title === "") throw new EventError(-32602, "Say what's wrong in a few words.");
  // A bot that reports in a loop doesn't fill the public list.
  await askEvents(env, sub, "reporting", {});
  const facts = [
    problem.work === null ? null : `- Work: \`${problem.work}\``,
    problem.report === null ? null : `- Diagnostics: report \`${problem.report}\` (private, the team can open it)`,
    problem.build === null ? null : `- Build: ${problem.build}`,
    `- Reported by: ${problem.by === null ? "Edit" : `${publicly(problem.by, []).slice(0, 60)}, through Edit's MCP server`}`,
  ].filter((one) => one !== null);
  const body = `${publicly(problem.what, problem.hide).slice(0, 4_000) || title}\n\n${facts.join("\n")}`;
  const github = async (path: string, init: { method: string; body?: string }) => {
    const answer = await send(`${REPO}${path}`, {
      ...init,
      headers: { authorization: `Bearer ${token}`, accept: "application/vnd.github+json", "x-github-api-version": "2022-11-28", "user-agent": "edit-relay", ...(init.body === undefined ? {} : { "content-type": "application/json" }) },
      signal: AbortSignal.timeout(15_000),
    });
    if (!answer.ok) {
      console.error(JSON.stringify({ route: "bots/report", github: answer.status, path }));
      throw new EventError(-32603, answer.status === 401 || answer.status === 403 || answer.status === 404 ? "GitHub refused Edit's key for reports: it needs renewing. Tell the person what went wrong instead." : "GitHub didn't take the report just now. Try again in a minute.");
    }
    return (await answer.json()) as unknown;
  };
  const open = await github(`/issues?state=open&per_page=100&labels=${encodeURIComponent(LABEL)}`, { method: "GET" });
  const same = (Array.isArray(open) ? open.filter(isObject) : []).find((one) => typeof one.title === "string" && typeof one.number === "number" && alike(one.title, title));
  if (same !== undefined) {
    await github(`/issues/${String(same.number)}/comments`, { method: "POST", body: JSON.stringify({ body: `It happened again.\n\n${body}` }) });
    return { issue: String(same.html_url), number: Number(same.number), added_to_existing: true };
  }
  const made = await github("/issues", { method: "POST", body: JSON.stringify({ title, body, labels: [LABEL] }) });
  if (!isObject(made)) throw new EventError(-32603, "GitHub didn't say where the report went.");
  return { issue: String(made.html_url), number: Number(made.number), added_to_existing: false };
}

/** `POST /v1/bots/report` from a computer: {title, what?, work?, report?, build?, hide?}. */
export async function reportRoute(request: Request, env: BotsEnv, send: Send, sub: string): Promise<Response> {
  const given: unknown = await request.json().catch(() => null);
  if (!isObject(given) || typeof given.title !== "string") return json(400, { error: "title says what's wrong." });
  const line = (value: unknown, shape: RegExp) => (typeof value === "string" && shape.test(value) ? value : null);
  try {
    return json(
      200,
      await fileProblem(env, send, sub, {
        title: given.title,
        what: typeof given.what === "string" ? given.what : "",
        work: line(given.work, /^(?:edit|script|idea|thumbnail):[\w-]{3,80}$/u),
        report: line(given.report, /^[\w-]{1,80}$/u),
        build: line(given.build, /^[\w.+-]{1,60}$/u),
        by: null,
        hide: Array.isArray(given.hide) ? given.hide.filter((one): one is string => typeof one === "string") : [],
      }),
    );
  } catch (error) {
    if (error instanceof EventError) return json(error.code === -32602 ? 400 : error.code === -32025 ? 429 : 502, { error: error.message });
    throw error;
  }
}
