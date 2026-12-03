// `edit thumbs` and `edit thumb`: the window's Thumbnails from a shell, on its routes (thumbnails/routes.ts), through
// this machine's running Edit:
//
//   thumbs                                     the team's thumbnails: id, title, channel, what it's doing, last change
//   thumb new "<idea>" [<picture>…] [--project <id> | --channel <name>]
//                                              a new one, as the window's New does: titled for the project (else the
//                                              idea), its channel the project's, the idea its guide, the pictures its
//                                              references; Claude makes it from them, followed to the end, then saved
//   thumb <id> "<instruction>" [<picture>…]   a message to its Claude (pictures beside it), followed, then saved
//   thumb <id> save                            the thumbnail as it's drawn now, as a picture
//   thumb <id> stop                            its Claude's turn stopped
//   thumb <id>                                 its title, channel, guide, versions and Claude's last words
//
// `thumb new` and `thumb <id> "<instruction>"` take `--on <machine>` or `--anywhere`: the turn runs on that machine of
// the farm (a `thumb` task, made_farm.ts; only where Claude is signed in), the pictures put on the thumbnail from here
// first; followed to its end, then the drawing it kept in the cloud saved here as ever.
//
// A thumbnail is named by its id, a part of it (its start, 3+ letters; any part, 5+), or its title (whole, else a part only it has). What's saved
// lands in `--out <dir>` (default a fresh folder in the temp directory), its path printed; a turn's progress goes to
// stderr (cli_client.ts `progress`): what Claude is on, on one line on a terminal, JSON lines otherwise.

import * as fs from "node:fs";
import * as path from "node:path";

import type { Thumbnail, ThumbRow } from "@edit/types/thumbnails";

import { ago, api, apiBytes, channelNames, checkFlags, flags, outDir, progress, resolveProject, table, wantHelp, width } from "./cli_client.ts";
import { farmOf, onFarm } from "./cli_make.ts";
import { matchChannel } from "./cli_teaching.ts";

const USAGE = `usage: edit thumbs [--json]
       edit thumb new "<idea>" [<picture>…] [--project <id> | --channel <name>] [--on <machine> | --anywhere] [--out <dir>] [--json]
       edit thumb <id|title> "<instruction>" [<picture>…] [--on <machine> | --anywhere] [--out <dir>] [--json]
       edit thumb <id|title> [save [--out <dir>] | stop] [--json]`;

/** How often a turn is looked at. */
const LOOK_MS = 2_000;

/** How long a message has to show as its turn before it's said not to have started. */
const START_MS = 60_000;

const PICTURES: Record<string, string> = { ".jpg": "image/jpeg", ".jpeg": "image/jpeg", ".png": "image/png", ".webp": "image/webp" };

type Flags = ReturnType<typeof flags>;

/** Runs `edit thumbs …` or `edit thumb …` (`args[0]` is which). */
export async function run(args: string[]): Promise<void> {
  const [command, ...rest] = args;
  const given = flags(rest);
  try {
    if (wantHelp(given)) return void console.log(USAGE);
    if (command === "thumbs") {
      checkFlags(given, [], USAGE);
      if (given.rest.length > 0) throw new Error(USAGE);
      const [{ thumbnails }, names] = await Promise.all([api<{ thumbnails: ThumbRow[] }>("GET", "/api/thumbnails"), channelNames()]);
      return void console.log(given.json ? JSON.stringify(thumbnails, null, 2) : thumbsTable(thumbnails, names));
    }
    const [ref, ...words] = given.rest;
    if (ref === undefined) throw new Error(USAGE);
    if (ref === "new") return await make(given, words);
    checkFlags(given, ["out", "o", "on", "anywhere"], USAGE);
    const farm = farmOf(given);
    const thumb = await resolveThumb(ref);
    if (farm !== null && (words.length === 0 || (words.length === 1 && (words[0] === "save" || words[0] === "stop")))) throw new Error("--on and --anywhere send a message to its Claude: edit thumb <id> \"<instruction>\" --anywhere");
    if (words.length === 0) return await show(given, thumb.id);
    if (words.length === 1 && words[0] === "save") return await save(given, thumb.id);
    if (words.length === 1 && words[0] === "stop") {
      const { stopped } = await api<{ stopped: boolean }>("POST", `/api/thumbnails/${encodeURIComponent(thumb.id)}/stop`);
      return void console.log(given.json ? JSON.stringify({ id: thumb.id, stopped }) : stopped ? `Stopped Claude on ${thumb.summary.title}` : `Claude wasn't working on ${thumb.summary.title}`);
    }
    const { text, pictures } = messageOf(words);
    await ask(given, thumb.id, text, pictures, farm);
  } catch (error) {
    console.error(`edit: ${error instanceof Error ? error.message : String(error)}`);
    process.exit(1);
  }
}

/** `edit thumbs`: a line each; the title cut first, then what it's doing, its channel by name. */
export function thumbsTable(rows: ThumbRow[], channels: Map<string, string>, room = width()): string {
  if (rows.length === 0) return "No thumbnails yet (edit thumb new \"<idea>\" makes one)";
  return table(
    rows.map((row) => ({
      id: row.id,
      title: row.summary.title,
      channel: row.summary.channel === undefined ? "" : (channels.get(row.summary.channel) ?? row.summary.channel),
      doing: row.summary.run === "running" || row.summary.run === "queued" ? (row.summary.step ?? row.summary.run) : row.summary.run === "failed" ? `failed: ${row.summary.step ?? "?"}` : "",
      changed: ago(row.updatedAt),
    })),
    ["id", "title", "channel", "doing", "changed"],
    ["title", "doing", "channel"],
    room,
    ["doing", "channel"],
  );
}

/** The thumbnail `ref` names: its id, a part of it, or its title (whole, else a part of only one). */
async function resolveThumb(ref: string): Promise<ThumbRow> {
  const { thumbnails } = await api<{ thumbnails: ThumbRow[] }>("GET", "/api/thumbnails");
  const want = ref.trim().toLowerCase();
  const tiers = [
    thumbnails.filter((row) => row.id === ref),
    want.length >= 3 ? thumbnails.filter((row) => row.id.startsWith(want) || (want.length >= 5 && row.id.includes(want))) : [],
    thumbnails.filter((row) => row.summary.title.toLowerCase() === want),
    want.length >= 3 ? thumbnails.filter((row) => row.summary.title.toLowerCase().includes(want)) : [],
  ];
  const found = tiers.find((tier) => tier.length > 0) ?? [];
  if (found.length === 1) return found[0]!;
  if (found.length === 0) throw new Error(`no thumbnail matches "${ref}" (edit thumbs lists them)`);
  throw new Error(`"${ref}" could be ${found.length} thumbnails:\n${thumbsTable(found, new Map())}`);
}

/** A message's words and the pictures given beside them (any word that's a picture file here). */
export function messageOf(words: string[]): { text: string; pictures: string[] } {
  const isPicture = (word: string) => PICTURES[path.extname(word).toLowerCase()] !== undefined && fs.existsSync(word);
  return { text: words.filter((word) => !isPicture(word)).join(" ").trim(), pictures: words.filter(isPicture).map((word) => path.resolve(word)) };
}

/** `edit thumb new`. */
async function make(given: Flags, words: string[]): Promise<void> {
  checkFlags(given, ["project", "channel", "out", "o", "on", "anywhere"], USAGE);
  const farm = farmOf(given);
  const { text: idea, pictures } = messageOf(words);
  if (idea === "" && pictures.length === 0) throw new Error(USAGE);
  if (given.has("project") && given.has("channel")) throw new Error("--project gives its channel: one or the other");
  let title = idea.split("\n")[0]!.slice(0, 120);
  let channel: string | null = null;
  const of = given.get("project");
  if (of !== undefined) {
    const found = await resolveProject(of);
    const { projects } = await api<{ projects: { id: string; channel: string | null }[] }>("GET", "/api/host/projects");
    title = found.name;
    channel = projects.find((one) => one.id === found.id)?.channel ?? null;
  }
  const named = given.get("channel");
  if (named !== undefined) {
    const list = (await api<{ channels: { key: string; title: string; handle: string | null; label?: string; archived: boolean }[] }>("GET", "/api/channels")).channels;
    const found = matchChannel(named, list);
    if (found.length !== 1) throw new Error(found.length === 0 ? `no channel matches "${named}"` : `"${named}" could be ${found.map((one) => one.title).join(", ")}`);
    channel = found[0]!.key;
  }
  const { id } = await api<{ id: string }>("POST", "/api/thumbnails", { title: title || "Thumbnail", brief: idea, ...(channel === null ? {} : { channel }) });
  if (!given.json) console.error(`edit: made ${id} (${title || "Thumbnail"})`);
  // As the window's New asks it (thumbnails/new.tsx).
  const asked = idea !== "" && pictures.length > 0 ? "Make it from the guide, with these reference pictures." : idea !== "" ? "Make it from the guide." : "Make it from these reference pictures.";
  await ask(given, id, asked, pictures, farm);
}

/**
 * A message to its Claude with `pictures` beside it, its turn followed to the end, then the thumbnail saved. `farm`:
 * the turn runs on that machine of the farm (made_farm.ts `thumbOnFarm`), followed as its task, then read here.
 */
async function ask(given: Flags, id: string, text: string, pictures: string[], farm: ReturnType<typeof farmOf> = null): Promise<void> {
  const at = encodeURIComponent(id);
  const images: string[] = [];
  for (const file of pictures) {
    const { bytes } = await apiBytes("POST", `/api/thumbnails/${at}/images?name=${encodeURIComponent(path.basename(file))}`, { bytes: fs.readFileSync(file), type: PICTURES[path.extname(file).toLowerCase()]! });
    images.push((JSON.parse(new TextDecoder().decode(bytes)) as { image: { id: string } }).image.id);
  }
  const asked = Date.now();
  // On the farm: its task to its end (a failure there said, and the command ends), then the turn as the cloud has it.
  if (farm !== null) await onFarm("thumb", { ...farm, thumb: { thumb: id, text, images } }, progress());
  else await api("POST", `/api/thumbnails/${at}/chat`, { text, images });
  const thumb = await follow(async () => (await api<{ thumb: Thumbnail }>("GET", `/api/thumbnails/${at}`)).thumb, asked);
  const run = thumb.run;
  const said = [...thumb.chat].reverse().find((turn) => turn.role === "claude" && turn.at >= asked - 5_000)?.text ?? run?.said ?? "";
  if (run?.state === "failed" || run?.state === "stopped") {
    if (given.json) console.log(JSON.stringify({ id, state: run.state, error: run.error ?? null, said }, null, 2));
    else console.error(`edit: Claude's turn ${run.state === "failed" ? `failed: ${run.error ?? "?"}` : "was stopped"}${said === "" ? "" : `\n${said}`}`);
    process.exit(1);
  }
  if (!given.json && said !== "") console.error(said);
  const file = thumb.design.layers.length === 0 ? null : await saveTo(given, thumb);
  if (given.json) console.log(JSON.stringify({ id, state: run?.state ?? null, said, path: file }, null, 2));
  else if (file !== null) console.log(file);
  else console.error("edit: nothing on it yet to save");
}

/**
 * Follows Claude's turn on a thumbnail or an idea (`look` reads it) started at `asked` to its end: done, failed or
 * stopped (a Mac that stopped renewing its lease: stopped). What it's on is said as it goes.
 */
export async function follow<T extends { run: { state: string; startedAt: number; step?: string } | null }>(look: () => Promise<T>, asked: number): Promise<T> {
  const bar = progress();
  try {
    for (;;) {
      const now = await look();
      const run = now.run;
      const ours = run !== null && run.startedAt >= asked - 2_000;
      if (ours && run.state !== "queued" && run.state !== "running") return now;
      if (!ours && Date.now() - asked > START_MS) throw new Error(`Claude didn't start within ${START_MS / 1000} s (edit logs says why)`);
      bar.say(null, ours ? `${run.state === "queued" ? "waiting its turn" : (run.step ?? "working")} · ${Math.round((Date.now() - run.startedAt) / 1000)} s` : "starting");
      await Bun.sleep(LOOK_MS);
    }
  } finally {
    bar.end();
  }
}

/** `edit thumb <id> save`. */
async function save(given: Flags, id: string): Promise<void> {
  const { thumb } = await api<{ thumb: Thumbnail }>("GET", `/api/thumbnails/${encodeURIComponent(id)}`);
  if (thumb.design.layers.length === 0) throw new Error(`${thumb.title} has nothing on it yet`);
  const file = await saveTo(given, thumb);
  console.log(given.json ? JSON.stringify({ id, path: file }) : file);
}

/** The thumbnail as it's drawn now, written into `--out` (or a fresh folder) as `<title>.png`: its path. */
async function saveTo(given: Flags, thumb: Thumbnail): Promise<string> {
  const { bytes, type } = await apiBytes("GET", `/api/thumbnails/${encodeURIComponent(thumb.id)}/render`);
  const dir = outDir(given, "thumb");
  const stem = thumb.title.replace(/[^\p{L}\p{N} _-]+/gu, " ").replace(/\s+/gu, " ").trim().slice(0, 80) || thumb.id;
  const file = path.join(dir, `${stem}${thumb.activeVersion === undefined ? "" : ` ${(thumb.versions ?? []).find((one) => one.id === thumb.activeVersion)?.name ?? ""}`.trimEnd()}.${type === "image/jpeg" ? "jpg" : type === "image/webp" ? "webp" : "png"}`);
  fs.writeFileSync(file, bytes);
  return file;
}

/** `edit thumb <id>`. */
async function show(given: Flags, id: string): Promise<void> {
  const [{ thumb }, names] = await Promise.all([api<{ thumb: Thumbnail }>("GET", `/api/thumbnails/${encodeURIComponent(id)}`), channelNames()]);
  if (given.json) return void console.log(JSON.stringify(thumb, null, 2));
  const versions = (thumb.versions ?? []).map((one) => `${one.name}${one.id === thumb.activeVersion ? " (showing)" : ""}${one.id === thumb.finalVersion ? " (final)" : ""}`);
  const last = [...thumb.chat].reverse().find((turn) => turn.role === "claude");
  const open = (thumb.comments ?? []).filter((one) => one.settled === undefined);
  console.log(
    [
      `${thumb.title} · ${thumb.id}${thumb.channel === undefined ? "" : ` · ${names.get(thumb.channel) ?? thumb.channel}`} · changed ${ago(thumb.updatedAt) || "?"} ago`,
      ...(thumb.brief === "" ? [] : [`Guide: ${thumb.brief}`]),
      `${thumb.design.layers.length} layers, ${thumb.images.length} pictures${versions.length === 0 ? "" : ` · versions ${versions.join(", ")}`}${open.length === 0 ? "" : ` · ${open.length} open comment${open.length === 1 ? "" : "s"}`}`,
      ...(thumb.run !== null && (thumb.run.state === "running" || thumb.run.state === "queued") ? [`Claude: ${thumb.run.step ?? thumb.run.state}`] : []),
      ...(last === undefined ? [] : [`Claude said: ${last.text}`]),
    ].join("\n"),
  );
}
