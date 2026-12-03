// `edit ideas` and `edit idea`: the window's Ideas from a shell, on its routes (ideas/routes.ts), through this
// machine's running Edit:
//
//   ideas                                        the ideas this person works on: id, title, channel, status, what
//                                                Claude is doing, last change
//   idea new <link>… ["<angle>"] [--channel <name>]
//                                                an idea a link (a YouTube video or an article), as Home's New does,
//                                                each repackaged by its Claude (followed to the end), its titles printed
//   idea <id> "<message>"                       a message to its Claude, followed; its answer and titles printed
//   idea <id> [stop]                             its titles, thumbnail guide, summary and card; its turn stopped
//
// An idea is named by its id, a part of it (its start, 3+ letters; any part, 5+), or its title (whole, else a part only it has). Claude's progress goes
// to stderr as `edit thumb`'s does (cli_thumbs.ts `follow`).

import type { Idea, IdeaRow, IdeasHome } from "@edit/types/ideas";

import { ago, api, channelNames, checkFlags, flags, table, wantHelp, width } from "./cli_client.ts";
import { matchChannel } from "./cli_teaching.ts";
import { follow } from "./cli_thumbs.ts";

const USAGE = `usage: edit ideas [--json]
       edit idea new <link>… ["<angle>"] [--channel <name>] [--json]
       edit idea <id|title> "<message>" [--json]
       edit idea <id|title> [stop] [--json]`;

type Flags = ReturnType<typeof flags>;

/** Runs `edit ideas …` or `edit idea …` (`args[0]` is which). */
export async function run(args: string[]): Promise<void> {
  const [command, ...rest] = args;
  const given = flags(rest);
  try {
    if (wantHelp(given)) return void console.log(USAGE);
    if (command === "ideas") {
      checkFlags(given, [], USAGE);
      if (given.rest.length > 0) throw new Error(USAGE);
      const [{ ideas }, names] = await Promise.all([api<IdeasHome>("GET", "/api/ideas"), channelNames()]);
      return void console.log(given.json ? JSON.stringify(ideas, null, 2) : ideasTable(ideas, names));
    }
    const [ref, ...words] = given.rest;
    if (ref === undefined) throw new Error(USAGE);
    if (ref === "new") return await make(given, words);
    checkFlags(given, [], USAGE);
    const row = await resolveIdea(ref);
    if (words.length === 0) return await show(given, row.id);
    if (words.length === 1 && words[0] === "stop") {
      const { stopped } = await api<{ stopped: boolean }>("POST", `/api/ideas/${encodeURIComponent(row.id)}/stop`);
      return void console.log(given.json ? JSON.stringify({ id: row.id, stopped }) : stopped ? `Stopped Claude on ${row.summary.title}` : `Claude wasn't working on ${row.summary.title}`);
    }
    const asked = Date.now();
    await api("POST", `/api/ideas/${encodeURIComponent(row.id)}/chat`, { text: words.join(" ") });
    await ended(given, row.id, asked);
  } catch (error) {
    console.error(`edit: ${error instanceof Error ? error.message : String(error)}`);
    process.exit(1);
  }
}

/** `edit ideas`: a line each; the title cut first, then what Claude is doing, its channel by name. */
export function ideasTable(rows: IdeaRow[], channels: Map<string, string>, room = width()): string {
  if (rows.length === 0) return 'No ideas yet (edit idea new <link> makes one)';
  return table(
    rows.map((row) => ({
      id: row.id,
      title: row.summary.title,
      channel: row.summary.channel === undefined ? "" : (channels.get(row.summary.channel) ?? row.summary.channel),
      status: row.place?.list ?? row.summary.status,
      doing: row.summary.run === "running" || row.summary.run === "queued" ? (row.summary.step ?? row.summary.run) : row.summary.run === "failed" ? `failed: ${row.summary.step ?? "?"}` : "",
      changed: ago(row.updatedAt),
    })),
    ["id", "title", "channel", "status", "doing", "changed"],
    ["title", "doing", "status", "channel"],
    room,
    ["doing", "channel", "status"],
  );
}

/** The idea `ref` names: its id, a part of it, or its title (whole, else a part of only one). */
async function resolveIdea(ref: string): Promise<IdeaRow> {
  const { ideas } = await api<IdeasHome>("GET", "/api/ideas");
  const want = ref.trim().toLowerCase();
  const tiers = [
    ideas.filter((row) => row.id === ref),
    want.length >= 3 ? ideas.filter((row) => row.id.startsWith(want) || (want.length >= 5 && row.id.includes(want))) : [],
    ideas.filter((row) => row.summary.title.toLowerCase() === want),
    want.length >= 3 ? ideas.filter((row) => row.summary.title.toLowerCase().includes(want)) : [],
  ];
  const found = tiers.find((tier) => tier.length > 0) ?? [];
  if (found.length === 1) return found[0]!;
  if (found.length === 0) throw new Error(`no idea matches "${ref}" (edit ideas lists them)`);
  throw new Error(`"${ref}" could be ${found.length} ideas:\n${ideasTable(found, new Map())}`);
}

/** `edit idea new`. */
async function make(given: Flags, words: string[]): Promise<void> {
  checkFlags(given, ["channel"], USAGE);
  const links = words.filter((word) => /^https?:\/\//iu.test(word));
  const steer = words.filter((word) => !links.includes(word)).join(" ").trim();
  if (links.length === 0) throw new Error(USAGE);
  let channel: string | undefined;
  const named = given.get("channel");
  if (named !== undefined) {
    const list = (await api<{ channels: { key: string; title: string; handle: string | null; label?: string; archived: boolean }[] }>("GET", "/api/channels")).channels;
    const found = matchChannel(named, list);
    if (found.length !== 1) throw new Error(found.length === 0 ? `no channel matches "${named}"` : `"${named}" could be ${found.map((one) => one.title).join(", ")}`);
    channel = found[0]!.key;
  }
  const asked = Date.now();
  const made = await api<{ ideas: { id: string; link: string }[]; refused: { link: string; why: string; id?: string }[] }>("POST", "/api/ideas", { links: links.join("\n"), steer, ...(channel === undefined ? {} : { channel }) });
  for (const one of made.refused) console.error(`edit: ${one.link}: ${one.why}${one.id === undefined ? "" : ` (edit idea ${one.id})`}`);
  for (const one of made.ideas) await ended(given, one.id, asked);
  if (made.refused.length > 0) process.exitCode = 1;
}

/** Its turn followed to the end, then its answer and titles said (failed or stopped: exit 1). */
async function ended(given: Flags, id: string, asked: number): Promise<void> {
  const idea = await follow(async () => (await api<{ idea: Idea }>("GET", `/api/ideas/${encodeURIComponent(id)}`)).idea, asked);
  const run = idea.run!;
  const said = [...idea.chat].reverse().find((turn) => turn.role === "claude" && turn.at >= asked - 5_000)?.text ?? run.said ?? "";
  const titles = idea.titles.map((one) => `${one.id === idea.main ? "* " : "  "}${one.text}`);
  if (given.json) console.log(JSON.stringify({ id, state: run.state, error: run.error ?? null, said, titles: idea.titles, main: idea.main }, null, 2));
  else console.log([`${id} · ${run.state === "done" ? "done" : run.state === "failed" ? `failed: ${run.error ?? "?"}` : run.state}`, ...(said === "" ? [] : [said]), ...titles].join("\n"));
  if (run.state !== "done") process.exitCode = 1;
}

/** `edit idea <id>`. */
async function show(given: Flags, id: string): Promise<void> {
  const [{ idea }, names] = await Promise.all([api<{ idea: Idea }>("GET", `/api/ideas/${encodeURIComponent(id)}`), channelNames()]);
  if (given.json) return void console.log(JSON.stringify(idea, null, 2));
  console.log(
    [
      `${idea.titles.find((one) => one.id === idea.main)?.text ?? idea.sources[0]?.title ?? id} · ${id}${idea.channel === undefined ? "" : ` · ${names.get(idea.channel) ?? idea.channel}`} · ${idea.status} · changed ${ago(idea.updatedAt) || "?"} ago`,
      ...(idea.titles.length > 1 ? ["Titles (* the card's):", ...idea.titles.map((one) => `${one.id === idea.main ? "* " : "  "}${one.text}`)] : []),
      ...(idea.thumbnailGuide === "" ? [] : [`Thumbnail guide: ${idea.thumbnailGuide}`]),
      ...(idea.summary === "" ? [] : [`Summary: ${idea.summary}`]),
      ...(idea.card === null ? [] : [`Card: ${idea.card.url} (${idea.card.list})`]),
      ...(idea.run !== null && (idea.run.state === "running" || idea.run.state === "queued") ? [`Claude: ${idea.run.step ?? idea.run.state}`] : []),
      ...(idea.skipped === null ? [] : [`Not repackaged: ${idea.skipped}`]),
    ].join("\n"),
  );
}
