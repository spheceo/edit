// `edit new`: a project made from a script, as Home's New project makes one (#39, Dec 1: the CLI couldn't make a
// project at all, and an agent `curl`ed the app's routes and polled them by hand).
//
//   edit new <script-url> [<url2> …] [--channel <name>] [--name "…"] [--start] [--wait] [--notify] [--hold-narration]
//
// Each link (a Google Doc script, Drive footage, YouTube videos: what New project takes) becomes its own project, all
// at once: its script read (`/api/scripts/preview`, which names it), the project made on the channel (`POST
// /api/projects`), the script attached and its import started (`/script`), as the app does it, a refused script leaving
// no empty project behind. A Trello card is Writer's first (#135): its script is started when none exists, and its edit
// is made from the finished script by writer_auto_edit.ts. Each line (id · short id · name) is printed as it's made. `--start`
// gives it Home's first message, "Start the editing workflow.", sent by Edit once its import is in (first_prompt.ts),
// so the first edit starts with nothing more from anyone. The channel: `--channel` (its name, label, handle or key),
// else the one used last on this machine, else the only one there is; said either way. The import's questions
// (footage it couldn't fetch) show in `edit project <p>`, answered with `edit answer`. `--wait` follows the imports
// until each is in or asks something (`edit wait import`, waits.ts); `--notify` tells the desktop then, the shell
// returning at once without `--wait`.

import { api, checkFlags, flags, resolveWriterScript, wantHelp } from "./cli_client.ts";
import { shortId } from "./short_id.ts";
import { needsFirstBuild, readTrelloCard, startWriterScript } from "./cli_writer_start.ts";

const USAGE = 'usage: edit new <script-url|writer-link|script-id> [<url2> …] [--channel <name>] [--name "…"] [--start] [--wait] [--notify] [--hold-narration] [--json]';

/** The first message `--start` gives a project: Home's, word for word (Home.tsx `create`). */
export const START = "Start the editing workflow.";

export interface Channel {
  key: string;
  title: string;
  label?: string;
  handle?: string | null;
  /** Whether the channel makes compilations (`/api/channels`): several videos are one case when it doesn't. */
  compilation?: boolean;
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

type Made = { url: string; id: string; short: string; name: string; channel: string | null; started: boolean; script?: string };

/** Whether `ref` could be a Writer script review link or Writer script id (not a Doc, Trello, Drive, or YouTube URL). */
function mayBeWriterRef(ref: string): boolean {
  const s = ref.trim();
  if (/^https?:\/\/feedback\.[^/]+\/r\//iu.test(s)) return true;
  if (/^https?:\/\//iu.test(s)) return false;
  return s.length >= 3;
}

/** One link or Writer script made into a project, its import started (and its first message given, with `start`). */
async function make(url: string, name: string | undefined, channel: Channel | null, explicitChannel: boolean, start: boolean, channels: readonly Channel[] = [], holdNarration = false): Promise<Made> {
  if (mayBeWriterRef(url)) {
    const writer = await resolveWriterScript(url).catch(() => null);
    if (writer !== null) {
      if (writer.status !== "ready") {
        const why = writer.status === "writing" ? "Writer is still writing it" : writer.status === "failed" ? "its build failed" : writer.status === "unwritten" ? "it isn't written yet" : `its import is ${writer.status}`;
        throw new Error(`${writer.title} can't start an edit: ${why}.`);
      }
      const imported = await api<{ project: string }>("POST", `/api/writer/handoff/${encodeURIComponent(writer.id)}/import`, explicitChannel && channel !== null ? { channel: channel.key } : {});
      if (holdNarration) await api("POST", `/api/projects/${encodeURIComponent(imported.project)}/narration-hold`, { hold: true });
      if (start) await api("POST", `/api/projects/${encodeURIComponent(imported.project)}/first-prompt`, { text: START });
      return { url, id: imported.project, short: shortId(imported.project), name: name?.trim() || writer.title, channel: (explicitChannel ? channel?.title : writer.channel) ?? null, started: start };
    }
  }
  if (url.includes("trello.com/c/")) {
    const card = await readTrelloCard(url);
    const { scripts } = await api<{ scripts: { id: string; title: string; trello?: string | null; building?: boolean }[] }>("GET", "/api/host/writer-scripts");
    const existing = scripts.find((one) => one.trello === card.url) ?? (card.scripted === true ? scripts.find((one) => one.title === card.name) : undefined);
    if (existing !== undefined) {
      // A script already made from the card is the one Writer finishes; an unwritten one is never laid out as a mute edit (#135).
      const detail = await api<{ status?: string; importStatus?: string; builtAt?: number; clips?: { kind?: string }[]; firstBuild?: unknown }>("GET", `/api/writer/scripts/${encodeURIComponent(existing.id)}`);
      // `status` is the writing state (writing, failed, unwritten, ready); whether its footage is in is `importStatus`.
      const footage = detail === null ? undefined : (detail.importStatus ?? detail.status);
      if (detail !== null && needsFirstBuild(detail)) {
        if (footage !== "ready" && detail.firstBuild === undefined) throw new Error(`${existing.title}: its script isn't written yet. Finish its import, then: edit script build ${shortId(existing.id)}`);
        if (footage === "ready" && detail.firstBuild === undefined && existing.building !== true) await api("POST", `/api/writer/scripts/${encodeURIComponent(existing.id)}/build`, { note: "", review: true });
        await api("POST", `/api/writer/scripts/${encodeURIComponent(existing.id)}/auto-edit`, { start, ...(start ? { prompt: START } : {}), card: card.url, ...(holdNarration ? { hold: true } : {}) });
        return { url, id: existing.id, short: shortId(existing.id), name: existing.title, channel: (explicitChannel ? channel?.title : card.channel) ?? null, started: start, script: existing.id };
      }
      const imported = await api<{ project: string }>("POST", `/api/writer/handoff/${encodeURIComponent(existing.id)}/import`, explicitChannel && channel !== null ? { channel: channel.key } : {});
      if (holdNarration) await api("POST", `/api/projects/${encodeURIComponent(imported.project)}/narration-hold`, { hold: true });
      if (start) await api("POST", `/api/projects/${encodeURIComponent(imported.project)}/first-prompt`, { text: START });
      return { url, id: imported.project, short: shortId(imported.project), name: name?.trim() || existing.title, channel: (explicitChannel ? channel?.title : card.channel) ?? null, started: start };
    }
    const key = explicitChannel && channel !== null ? channel.key : (card.channel ?? channel?.key ?? null);
    if (key === null) throw new Error("say which channel with --channel");
    if (explicitChannel) await api("POST", "/api/writer/trello/remember", { board: card.board ?? null, boardName: card.boardName ?? null, list: card.list ?? null, listName: card.listName ?? null, channel: key }).catch(() => undefined);
    const started = await startWriterScript([url], { channel: key, oneCase: channels.find((one) => one.key === key)?.compilation === false, title: name, build: true, card });
    await api("POST", `/api/writer/scripts/${encodeURIComponent(started.script.id)}/auto-edit`, { start, ...(start ? { prompt: START } : {}), card: card.url, ...(holdNarration ? { hold: true } : {}) });
    const channelTitle = channels.find((one) => one.key === key)?.title ?? key;
    return { url, id: started.script.id, short: shortId(started.script.id), name: started.script.title, channel: channelTitle, started: start, script: started.script.id };
  }
  const picked = channel;
  const preview = await api<{ title?: string; style?: string; files?: number }>("POST", "/api/scripts/preview", { url });
  const title = (name ?? preview.title ?? "").trim() || "Untitled";
  const { project } = await api<{ project: { id: string; name: string } }>("POST", "/api/projects", {
    name: title,
    ...(channel !== null ? { channel: channel.key } : preview.style !== undefined ? { style: preview.style } : {}),
    // The team's own project, as Home's New project makes one (not a hidden test project).
    person: true,
  });
  try {
    if (holdNarration) await api("POST", `/api/projects/${encodeURIComponent(project.id)}/narration-hold`, { hold: true });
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
  checkFlags(given, ["channel", "name", "start", "wait", "notify", "hold-narration"], USAGE);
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
        const one = await make(url, name, channel, asked !== undefined, start, channels, given.has("hold-narration"));
        made.push(one);
        if (!given.json) console.log(one.script === undefined ? `${one.id}  ${one.short}  ${one.name}` : `${one.id}  ${one.short}  ${one.name}  Writer script started; its edit is made once the script is written`);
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
    const codes = await Promise.all(
      made.map((one) =>
        one.script === undefined
          ? waitAndSay({ what: "import", project: one.id }, { name: one.name, notify, json: given.json })
          : waitAndSay({ what: "script", script: one.script }, { name: one.name, notify, json: given.json }),
      ),
    );
    code = Math.max(code, ...codes);
  } else if (notify) {
    // The server waits (a watch) and tells the desktop when each is in or asks something; the shell goes on.
    for (const one of made) await api("POST", "/api/watches", one.script === undefined ? { what: "import", project: one.id, since: Date.now(), notify: true } : { what: "script", script: one.script, since: Date.now(), notify: true });
    if (!given.json && made.length > 0) {
      if (made.every((one) => one.script !== undefined)) console.error(`edit: the desktop is told when ${made.length === 1 ? "it is" : "each is"} written or asks something (edit watches)`);
      else console.error(`edit: the desktop is told when ${made.length === 1 ? "its import is" : "each import is"} in or asks something (edit watches)`);
    }
  } else if (!given.json && made.length > 0) {
    if (made.every((one) => one.script !== undefined)) console.error("edit: writing the script; its edit is made once it's written");
    else console.error(`edit: importing${start ? ", then the first edit starts by itself" : ""}; edit project <id> says how it's going`);
  }
  if (code !== 0) process.exit(code);
}
