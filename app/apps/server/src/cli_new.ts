// `edit new`: a project made from a script, as Home's New project makes one (#39, Dec 1: the CLI couldn't make a
// project at all, and an agent `curl`ed the app's routes and polled them by hand).
//
//   edit new <script-url> [<url2> …] [--channel <name>] [--name "…"] [--start] [--wait] [--notify]
//
// Each link (a Google Doc script, a Trello card, Drive footage, YouTube videos: what New project takes) becomes its
// own project, all at once: its script read (`/api/scripts/preview`, which names it), the project made on the channel
// (`POST /api/projects`), the script attached and its import started (`/script`), as the app does it, a refused script
// leaving no empty project behind. Each project's line (id · short id · name) is printed as it's made. `--start`
// gives it Home's first message, "Start the editing workflow.", sent by Edit once its import is in (first_prompt.ts),
// so the first edit starts with nothing more from anyone. The channel: `--channel` (its name, label, handle or key),
// else the one used last on this machine, else the only one there is; said either way. The import's questions
// (footage it couldn't fetch) show in `edit project <p>`, answered with `edit answer`. `--wait` follows the imports
// until each is in or asks something (`edit wait import`, waits.ts); `--notify` tells the desktop then, the shell
// returning at once without `--wait`.

import { api, checkFlags, flags, resolveWriterScript, wantHelp } from "./cli_client.ts";
import { shortId } from "./short_id.ts";

const USAGE = 'usage: edit new <script-url|writer-link|script-id> [<url2> …] [--channel <name>] [--name "…"] [--start] [--wait] [--notify] [--json]';

/** The first message `--start` gives a project: Home's, word for word (Home.tsx `create`). */
export const START = "Start the editing workflow.";

export interface Channel {
  key: string;
  title: string;
  label?: string;
  handle?: string | null;
}

const slug = (text: string) => text.toLowerCase().replace(/[^a-z0-9]+/gu, "");

/** The channel `name` names: its key, title, label or handle, whole (any case, spaces and signs aside), else a unique part. */
export function channelNamed(name: string, channels: readonly Channel[]): Channel {
  const wanted = slug(name);
  const names = (one: Channel) => [one.key, one.title, one.label ?? "", one.handle ?? ""].map(slug).filter((one) => one !== "");
  const exact = channels.filter((one) => one.key === name || names(one).includes(wanted));
  if (exact.length === 1) return exact[0]!;
  const part = wanted === "" ? [] : channels.filter((one) => names(one).some((each) => each.includes(wanted)));
  if (part.length === 1) return part[0]!;
  const listed = channels.map((one) => one.title).join(", ");
  throw new Error(part.length > 1 ? `--channel ${name} could be ${part.map((one) => one.title).join(" or ")}` : `no channel is called ${name}: ${listed || "none is given to you"}`);
}

/** When a project was made, from its id (`p<ms>-<n>`); 0 when it doesn't say. */
const madeAt = (id: string) => Number(/^p(\d+)-/u.exec(id)?.[1] ?? 0);

/**
 * The channel a new project goes on with no --channel, and why: the one this machine's newest project with a channel
 * is on (the last used), else the only one there is. Null with none to choose from: it's asked for.
 */
export function defaultChannel(channels: readonly Channel[], projects: readonly { id: string; channel: string | null }[]): { channel: Channel; why: string } | null {
  const newest = projects
    .filter((one) => one.channel !== null && channels.some((channel) => channel.key === one.channel))
    .sort((a, b) => madeAt(b.id) - madeAt(a.id))[0];
  if (newest !== undefined) return { channel: channels.find((one) => one.key === newest.channel)!, why: "the last one used" };
  if (channels.length === 1) return { channel: channels[0]!, why: "the only one" };
  return null;
}

type Made = { url: string; id: string; short: string; name: string; channel: string | null; started: boolean };

/** Whether `ref` could be a Writer script review link or Writer script id (not a Doc, Trello, Drive, or YouTube URL). */
function mayBeWriterRef(ref: string): boolean {
  const s = ref.trim();
  if (/^https?:\/\/feedback\.[^/]+\/r\//iu.test(s)) return true;
  if (/^https?:\/\//iu.test(s)) return false;
  return s.length >= 3;
}

/** One link or Writer script made into a project, its import started (and its first message given, with `start`). */
async function make(url: string, name: string | undefined, channel: Channel | null, explicitChannel: boolean, start: boolean, channels: readonly Channel[] = []): Promise<Made> {
  if (mayBeWriterRef(url)) {
    const writer = await resolveWriterScript(url).catch(() => null);
    if (writer !== null) {
      if (writer.status !== "ready") {
        const why = writer.status === "writing" ? "Writer is still writing it" : writer.status === "failed" ? "its build failed" : writer.status === "unwritten" ? "it isn't written yet" : `its import is ${writer.status}`;
        throw new Error(`${writer.title} can't start an edit: ${why}.`);
      }
      const imported = await api<{ project: string }>("POST", `/api/writer/handoff/${encodeURIComponent(writer.id)}/import`, explicitChannel && channel !== null ? { channel: channel.key } : {});
      if (start) await api("POST", `/api/projects/${encodeURIComponent(imported.project)}/first-prompt`, { text: START });
      return { url, id: imported.project, short: shortId(imported.project), name: name?.trim() || writer.title, channel: (explicitChannel ? channel?.title : writer.channel) ?? null, started: start };
    }
  }
  let picked = channel;
  let trelloPlace: Record<string, unknown> | null = null;
  if (url.includes("trello.com/c/")) {
    const card = await api<{ channel?: string | null; board?: string | null; boardName?: string | null; list?: string | null; listName?: string | null }>("POST", "/api/writer/trello/card", { link: url }).catch(() => null);
    trelloPlace = card === null ? null : { board: card.board ?? null, boardName: card.boardName ?? null, list: card.list ?? null, listName: card.listName ?? null };
    if (!explicitChannel && card?.channel) {
      const proposed = channels.find((one) => one.key === card.channel);
      if (proposed !== undefined) picked = proposed;
    }
  }
  if (explicitChannel && picked !== null && trelloPlace !== null) await api("POST", "/api/writer/trello/remember", { ...trelloPlace, channel: picked.key }).catch(() => undefined);
  const preview = await api<{ title?: string; style?: string; files?: number }>("POST", "/api/scripts/preview", { url });
  const title = (name ?? preview.title ?? "").trim() || "Untitled";
  const { project } = await api<{ project: { id: string; name: string } }>("POST", "/api/projects", {
    name: title,
    ...(channel !== null ? { channel: channel.key } : preview.style !== undefined ? { style: preview.style } : {}),
    // The team's own project, as Home's New project makes one (not a hidden test project).
    person: true,
  });
  try {
    await api("POST", `/api/projects/${encodeURIComponent(project.id)}/script`, { url });
  } catch (error) {
    // A script refused leaves no empty project behind (Home's rule).
    await api("DELETE", `/api/projects/${encodeURIComponent(project.id)}`).catch(() => undefined);
    throw error;
  }
  if (start) await api("POST", `/api/projects/${encodeURIComponent(project.id)}/first-prompt`, { text: START });
  return { url, id: project.id, short: shortId(project.id), name: project.name, channel: picked?.title ?? null, started: start };
}

/** `edit new …` (`args` after the command's name). */
export async function run(args: string[]): Promise<void> {
  const given = flags(args);
  if (wantHelp(given)) {
    console.log(USAGE);
    return;
  }
  checkFlags(given, ["channel", "name", "start", "wait", "notify"], USAGE);
  const urls = given.rest.filter((one) => one.trim() !== "");
  if (urls.length === 0) throw new Error(USAGE);
  const name = given.get("name");
  if (name !== undefined && urls.length > 1) throw new Error("--name names one project: give it with one link (each of several is named from its script)");
  const { channels } = await api<{ channels: Channel[] }>("GET", "/api/channels");
  let channel: Channel | null = null;
  const asked = given.get("channel");
  if (channels.length > 0) {
    if (asked !== undefined) channel = channelNamed(asked, channels);
    else {
      const { projects } = await api<{ projects: { id: string; channel: string | null }[] }>("GET", "/api/host/projects");
      const picked = defaultChannel(channels, projects);
      const needsPicked = urls.some((url) => !mayBeWriterRef(url) && !url.includes("trello.com/c/"));
      if (picked === null && needsPicked) throw new Error(`say which channel with --channel: ${channels.map((one) => one.title).join(", ")}`);
      if (picked !== null) {
        channel = picked.channel;
        if (!given.json && needsPicked) console.error(`edit: on ${channel.title} (${picked.why}; a Trello card's own channel wins, and --channel picks another)`);
      }
    }
  } else if (asked !== undefined) throw new Error("no channel is given to you here (or channels are off): leave --channel out");
  const start = given.has("start");
  const made: Made[] = [];
  const failed: { url: string; error: string }[] = [];
  // All at once: each link's line as it's made.
  await Promise.all(
    urls.map(async (url) => {
      try {
        const one = await make(url, name, channel, asked !== undefined, start, channels);
        made.push(one);
        if (!given.json) console.log(`${one.id}  ${one.short}  ${one.name}`);
      } catch (error) {
        const said = error instanceof Error ? error.message : String(error);
        failed.push({ url, error: said });
        if (!given.json) console.error(`edit: ${url}: ${said}`);
      }
    }),
  );
  if (given.json) console.log(JSON.stringify({ made, failed }, null, 2));
  let code = failed.length > 0 ? 1 : 0;
  const notify = given.has("notify");
  if (given.has("wait")) {
    // Each import to its end, side by side (`edit wait import`, waits.ts): in, or what it asks (edit answer).
    const { waitAndSay } = await import("./cli_wait.ts");
    const codes = await Promise.all(made.map((one) => waitAndSay({ what: "import", project: one.id }, { name: one.name, notify, json: given.json })));
    code = Math.max(code, ...codes);
  } else if (notify) {
    // The server waits (a watch) and tells the desktop when each is in or asks something; the shell goes on.
    for (const one of made) await api("POST", "/api/watches", { what: "import", project: one.id, since: Date.now(), notify: true });
    if (!given.json && made.length > 0) console.error(`edit: the desktop is told when ${made.length === 1 ? "its import is" : "each import is"} in or asks something (edit watches)`);
  } else if (!given.json && made.length > 0) console.error(`edit: importing${start ? ", then the first edit starts by itself" : ""}; edit project <id> says how it's going`);
  if (code !== 0) process.exit(code);
}
