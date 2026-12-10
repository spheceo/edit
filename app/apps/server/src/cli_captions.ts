// `edit transcribe` and `edit words`: the caption tools a person or an external agent needs without opening the
// editor (#158, #188). `transcribe` hears one stretch of a media item again through the same MCP tool the agent has;
// `words` shows the one word list the captions are starred and muted from, and adds a channel word through set_addon.

import { api, checkFlags, flags, resolveProject, table, wantHelp } from "./cli_client.ts";

const TRANSCRIBE_USAGE = "usage: edit transcribe <project> --range <start>-<end> [--media <id|name>] [--json]";
const WORDS_USAGE = "usage: edit words [--channel <name|key>] [--json] | edit words add <word> --channel <name|key> --starred|--muted [--json]";

type Flags = ReturnType<typeof flags>;
type Part = { type: string; text?: string };

/** Calls an MCP tool and returns its text answer, exiting 1 when it refuses. */
async function toolText(name: string, args: Record<string, unknown>, project: string | null): Promise<string> {
  const answer = await api<{ result?: { content?: Part[]; isError?: boolean }; error?: { message?: string } }>(
    "POST",
    `/mcp${project === null ? "" : `?project=${encodeURIComponent(project)}`}`,
    { jsonrpc: "2.0", id: 1, method: "tools/call", params: { name, arguments: args } },
  );
  if (answer.error !== undefined) throw new Error(answer.error.message ?? "the tool call failed");
  const result = answer.result ?? {};
  const text = (result.content ?? []).filter((part) => part.type === "text").map((part) => part.text ?? "").filter((one) => one !== "").join("\n");
  if (result.isError === true) {
    console.error(text || `${name} failed`);
    process.exit(1);
  }
  return text;
}

function seconds(value: string, what: string): number {
  const n = Number(value);
  if (!Number.isFinite(n) || n < 0) throw new Error(`${what} is seconds: a number`);
  return n;
}

/** `--range 12-34.5`, in seconds. */
function rangeOf(given: Flags): [number, number] | null {
  const raw = given.get("range");
  if (raw === undefined) return null;
  const match = /^([0-9]+(?:\.[0-9]+)?)-([0-9]+(?:\.[0-9]+)?)$/u.exec(raw);
  if (match === null) throw new Error("--range is start-end in seconds, like --range 82.5-91");
  const [start, end] = [seconds(match[1]!, "range start"), seconds(match[2]!, "range end")];
  if (end <= start) throw new Error("--range's end must be after its start");
  return [start, end];
}

async function transcribe(given: Flags): Promise<void> {
  checkFlags(given, ["range", "media"], TRANSCRIBE_USAGE);
  const [query] = given.rest;
  if (query === undefined) throw new Error(TRANSCRIBE_USAGE);
  const range = rangeOf(given);
  if (range === null) throw new Error(`${TRANSCRIBE_USAGE}\nA range is required, so a bad stretch is heard again instead of the whole file.`);
  const found = await resolveProject(query);
  const { project } = await api<{ project: { media: { id: string; name: string; kind: string; has_audio?: boolean }[] } }>("GET", `/api/projects/${encodeURIComponent(found.id)}`);
  const audible = project.media.filter((one) => one.has_audio === true && (one.kind === "video" || one.kind === "audio"));
  const wanted = given.get("media");
  const media = wanted === undefined ? audible[0] : audible.find((one) => one.id === wanted || one.name === wanted);
  if (media === undefined) throw new Error(wanted === undefined ? "this project has no audible footage to transcribe" : `no audible media matches "${wanted}"`);
  const text = await toolText("transcribe", { media_id: media.id, start: range[0], end: range[1], again: true }, found.id);
  console.log(given.json ? JSON.stringify({ project: found.id, media: media.id, range, result: text }, null, 2) : text);
}

interface WordList {
  channel: string;
  on: boolean;
  built_in: string[];
  list_additions: string[];
  channel_additions: string[];
  starred_additions: string[];
  muted: string[];
  starred: string[];
}

async function channelKey(query: string): Promise<string> {
  const { channels } = await api<{ channels: { key: string; title: string; handle: string | null }[] }>("GET", "/api/channels");
  const want = query.trim().toLowerCase().replace(/^@/u, "");
  const exact = channels.filter((one) => [one.key, one.title, one.handle ?? ""].some((name) => name.toLowerCase().replace(/^@/u, "") === want));
  const found = exact.length > 0 ? exact : channels.filter((one) => [one.key, one.title, one.handle ?? ""].some((name) => name.toLowerCase().includes(want)));
  if (found.length === 1) return found[0]!.key;
  if (found.length === 0) throw new Error(`no channel matches "${query}"`);
  throw new Error(`"${query}" could be ${found.length} channels:\n${table(found.map((one) => ({ key: one.key, name: one.title })), ["key", "name"])}`);
}

async function words(given: Flags): Promise<void> {
  const adding = given.rest[0] === "add";
  checkFlags(given, adding ? ["channel", "starred", "muted"] : ["channel"], WORDS_USAGE);
  let channel = given.get("channel");
  if (channel === undefined) {
    const { channels } = await api<{ channels: { key: string }[] }>("GET", "/api/channels");
    if (channels.length === 1) channel = channels[0]!.key;
    else throw new Error("--channel is required when there isn't exactly one channel");
  }
  const key = await channelKey(channel);
  if (!adding) {
    const list = await api<WordList>("GET", `/api/host/channels/${encodeURIComponent(key)}/words`);
    if (given.json) {
      console.log(JSON.stringify(list, null, 2));
      return;
    }
    const rows = [
      ...list.built_in.map((word) => ({ word, where: "built in", starred: "yes", muted: "yes" })),
      ...list.list_additions.map((word) => ({ word, where: list.on ? "channel list" : "channel list (off)", starred: list.on ? "yes" : "no", muted: list.on ? "yes" : "no" })),
      ...list.channel_additions.map((word) => ({ word, where: list.on ? "channel" : "channel (off)", starred: list.on ? "yes" : "no", muted: list.on ? "yes" : "no" })),
      ...list.starred_additions.map((word) => ({ word, where: list.on ? "channel" : "channel (off)", starred: list.on ? "yes" : "no", muted: "no" })),
    ];
    console.log(table(rows, ["word", "where", "starred", "muted"], ["word"]));
    return;
  }
  const word = given.rest[1];
  if (word === undefined || word.trim() === "") throw new Error(WORDS_USAGE);
  if (given.has("starred") === given.has("muted")) throw new Error("say --starred or --muted");
  const { projects } = await api<{ projects: { id: string; channel: string | null }[] }>("GET", "/api/host/projects");
  const project = projects.find((one) => one.channel === key);
  if (project === undefined) throw new Error(`${key} has no project on this machine to set the word through`);
  const before = await api<WordList>("GET", `/api/host/channels/${encodeURIComponent(key)}/words`);
  const own = [...before.channel_additions, ...before.starred_additions].map((one) => one.split("=")[0]!.trim().toLowerCase());
  if (own.includes(word.trim().toLowerCase())) {
    console.log(`${word} is already on ${key}'s word list`);
    return;
  }
  // Each setting merges over what's already there: read it, add this one, set the whole list back.
  const settingKey = given.has("muted") ? "words" : "starred";
  const existing = settingKey === "words" ? before.channel_additions : before.starred_additions;
  const settings = { [settingKey]: [...existing, word.trim()] };
  const text = await toolText("set_addon", { name: "muted-words", on: true, settings, reason: `edit words add ${word}` }, project.id);
  console.log(given.json ? JSON.stringify({ channel: key, word, result: text }, null, 2) : text);
}

/** `edit transcribe …` / `edit words …` (`args` after the command name). */
export async function run(command: string, args: string[]): Promise<void> {
  const given = flags(args);
  if (wantHelp(given)) {
    console.log(command === "transcribe" ? TRANSCRIBE_USAGE : WORDS_USAGE);
    return;
  }
  try {
    if (command === "transcribe") return await transcribe(given);
    return await words(given);
  } catch (error) {
    console.error(`edit: ${error instanceof Error ? error.message : String(error)}`);
    process.exit(2);
  }
}
