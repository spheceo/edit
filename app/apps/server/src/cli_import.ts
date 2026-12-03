// `edit import <id> <file|folder|link>… [--place]`: footage into a project, as the window's file browser brings it
// (`POST /api/projects/{id}/import` for files and folders on this machine, `…/import-drive` for a Google Drive file or
// folder link, downloaded here first). `--place`: each also put on the timeline, as the browser's toggle does. What it
// added is printed, a line each, and what it couldn't, on stderr (exit 1). While it works, how long it's been goes to
// stderr (cli_client.ts `progress`).

import * as fs from "node:fs";
import * as path from "node:path";

import { api, checkFlags, flags, progress, resolveProject, wantHelp } from "./cli_client.ts";

const USAGE = "usage: edit import <project> <file|folder|Drive link>… [--place] [--json]";

/** A Drive download of a whole folder can take long: the call waits this long for it. */
const IMPORT_MS = 3 * 3600_000;

type Imported = { added: string[]; errors: string[]; project: { media: { id: string; name: string }[] } | null };

export async function run(args: string[]): Promise<void> {
  const given = flags(args);
  try {
    if (wantHelp(given)) return void console.log(USAGE);
    checkFlags(given, ["place"], USAGE);
    const [query, ...things] = given.rest;
    if (query === undefined || things.length === 0) throw new Error(USAGE);
    const links = things.filter((one) => /^https?:\/\//iu.test(one));
    const paths = things.filter((one) => !links.includes(one)).map((one) => path.resolve(one));
    const missing = paths.filter((one) => !fs.existsSync(one));
    if (missing.length > 0) throw new Error(`not here: ${missing.join(", ")}`);
    const found = await resolveProject(query);
    const at = `/api/projects/${encodeURIComponent(found.id)}`;
    const place = given.has("place");
    const bar = progress();
    const began = Date.now();
    const ticking = setInterval(() => bar.say(null, `importing into ${found.name} · ${Math.round((Date.now() - began) / 1000)} s`), 1_000);
    const done: Imported[] = [];
    try {
      if (paths.length > 0) done.push(await api<Imported>("POST", `${at}/import`, { paths, place }, IMPORT_MS));
      for (const url of links) done.push(await api<Imported>("POST", `${at}/import-drive`, { url, place }, IMPORT_MS));
    } finally {
      clearInterval(ticking);
      bar.end();
    }
    const media = new Map((done.at(-1)?.project?.media ?? []).map((one) => [one.id, one.name]));
    const added = done.flatMap((one) => one.added).map((id) => ({ id, name: media.get(id) ?? id }));
    const errors = done.flatMap((one) => one.errors);
    if (given.json) console.log(JSON.stringify({ project: found.id, added, errors }, null, 2));
    else {
      for (const one of added) console.log(one.name);
      for (const error of errors) console.error(`edit: ${error}`);
      if (added.length === 0 && errors.length === 0) console.error("edit: nothing new: it has these already");
    }
    if (errors.length > 0) process.exit(1);
  } catch (error) {
    console.error(`edit: ${error instanceof Error ? error.message : String(error)}`);
    process.exit(1);
  }
}
