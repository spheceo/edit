// `edit review`: work on a review after its export exists. `upload` shares the newest whole export again without
// exporting again (a cloud failure during a share no longer costs another export); `pull` downloads the exact review
// copy a reviewer is shown, and `pull --full` the newest export only the cloud still holds (#165).

import { api, checkFlags, flags, resolveProject, wantHelp } from "./cli_client.ts";

export const USAGE = "use edit review upload <project>, or edit review pull <project> [--full] (--full: the newest export only the cloud still holds, at full quality)";

interface ExportRow {
  path: string;
  whole: boolean;
  missing: boolean;
  finished_ms: number;
  place?: string;
}

export async function run(args: string[]): Promise<void> {
  const given = flags(args);
  if (wantHelp(given)) {
    console.log(USAGE);
    return;
  }
  const [what, query, ...rest] = given.rest;
  if ((what !== "upload" && what !== "pull") || query === undefined || rest.length > 0) throw new Error(USAGE);
  checkFlags(given, ["full"], USAGE);
  const project = await resolveProject(query);
  const id = encodeURIComponent(project.id);
  if (what === "pull" && given.has("full")) {
    const done = await api<{ path: string; bytes: number }>("POST", `/api/projects/${id}/exports/fetch`, {});
    return console.log(given.json ? JSON.stringify(done, null, 2) : `Brought the export back: ${done.path}`);
  }
  if (what === "pull") {
    const done = await api<{ path: string; version: number; bytes: number }>("POST", `/api/projects/${id}/review/pull`, {});
    return console.log(given.json ? JSON.stringify(done, null, 2) : `Pulled the review's v${done.version} file: ${done.path}`);
  }
  const exports = await api<ExportRow[]>("GET", `/api/projects/${id}/exports`).catch(() => []);
  const newest = [...exports].filter((one) => one.whole === true && !one.missing).sort((a, b) => b.finished_ms - a.finished_ms)[0];
  if (newest === undefined) throw new Error(`no whole export of ${project.name} is on this computer: export it first, or fetch its cloud copy`);
  const done = await api<{ url?: string; version?: number; started?: boolean }>("POST", `/api/projects/${id}/review/share`, { path: newest.path });
  console.log(given.json ? JSON.stringify(done, null, 2) : done.url !== undefined ? `Uploaded as v${done.version} on the review link: ${done.url}` : `Uploading ${newest.path} to the review link (edit jobs follows it)`);
}
