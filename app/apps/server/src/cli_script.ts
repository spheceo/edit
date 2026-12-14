// `edit scripts` and `edit script` (#54): Writer script commands mirroring `edit projects` / `edit project`.
//
//   edit scripts                                         id · short · title · channel · status · review link
//   edit script <id|review link> [--outline]             stage, revision, pending proposals (before → after), review version;
//                                                        --outline shows cut-ins with role and clips with length and words
//   edit script revise <id|link> "<request>" [--wait]    start a revision (with --wait, follows to completion and prints proposals)
//   edit script proposals <id|link> [accept|reject] [<pid>…]  list, accept or reject pending wording proposals
//   edit script share <id|link> [--wait]                 publish a new version to the review link
//   edit script new <url…> [--channel <name>] [--title <title>] [--note <note>] [--wait]   start one from footage or a Trello card
//   edit script build <id|link> [--note <note>] [--no-review] [--wait]     start or retry its build
//   edit script versions <id|link>                       its saved versions, newest first: who made each and what changed
//   edit script restore <id|link> <version>              saves that version as the script again (itself a new version);
//                                                        how a cut wiped by an edit synced back over it comes back (#189)

import { ago, api, channelNames, channelWords, checkFlags, clip, flags, resolveWriterScript, table, wantHelp, width, type WriterScriptRef } from "./cli_client.ts";
import { duration, waitAndSay } from "./cli_wait.ts";
import { channelFromCard, needsFirstBuild, readTrelloCard, startWriterScript, type TrelloCardForScript } from "./cli_writer_start.ts";
import { channelNamed, defaultChannel, type Channel } from "./cli_new.ts";
import { shortId } from "./short_id.ts";

export { needsFirstBuild } from "./cli_writer_start.ts";

export const SCRIPTS_USAGE = "usage: edit scripts [--all] [--json]";
export const SCRIPT_USAGE = `usage:
  edit script <id|review link> [--outline] [--json]
  edit script pull <id|title|review link> [--json]
  edit script new <youtube|drive|trello url…> [--channel <name>] [--title <title>] [--note <note>] [--wait] [--timeout 8h] [--notify] [--json]
  edit script build <id|review link> [--note <note>] [--no-review] [--wait] [--timeout 8h] [--notify] [--json]
  edit script revise <id|review link> "<request>" [--wait] [--timeout 1h] [--notify] [--json]
  edit script proposals <id|review link> [accept|reject] [<pid>…] [--json]
  edit script share <id|review link> [--wait] [--timeout 1h] [--notify] [--json]
  edit script versions <id|review link> [--json]
  edit script restore <id|review link> <version> [--json]`;

interface Proposal {
  id: string;
  cutIn: string;
  before?: string;
  after: string;
}

interface ScriptDetail {
  id: string;
  title: string;
  channel?: string | null;
  status: string;
  stage?: string | null;
  revision: number;
  durationMs?: number;
  review?: { url: string; version: number; sharedAt?: number } | null;
  proposals?: Proposal[];
  clips?: { id: string; kind?: string; narration?: string }[];
  builtAt?: number;
  edit?: { project: string } | null;
  sharing?: { stage?: string } | null;
  previewUp?: string;
}

interface BuildInfo {
  running: boolean;
  stage?: string;
  report?: string | null;
  error?: string | null;
}

interface OutlineFootage {
  id: string;
  short: string;
  title: string;
  commentary: false;
  durationMs: number;
  items: (
    | { index: number; id: string; kind: "cut-in"; role: string; narration: string; proposal?: { id: string; after: string }; notes: string[] }
    | { index: number; id: string; kind: "clip"; startMs: number; endMs: number; durationMs: number; part: string | null; words: string; wordCount: number; notes: string[] }
  )[];
}

interface OutlineCommentary {
  id: string;
  short: string;
  title: string;
  commentary: true;
  sections: { index: number; heading: string; paragraphs: { index: number; id: string | null; words: number; clips: number; text: string }[] }[];
}

function clock(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000));
  const m = Math.floor(s / 60);
  const rem = String(s % 60).padStart(2, "0");
  return m >= 60 ? `${Math.floor(m / 60)}:${String(m % 60).padStart(2, "0")}:${rem}` : `${m}:${rem}`;
}

/** `edit scripts`: a line each, its channel by name; the title, review link and full id cut first, then left out from the full id. */
export function scriptsTable(scripts: readonly WriterScriptRef[], room = width(), channels = new Map<string, string>()): string {
  if (scripts.length === 0) return "No Writer scripts yet";
  const showWhere = scripts.some((one) => one.here === false);
  return table(
    scripts.map((one) => ({
      short: one.short,
      id: one.id,
      title: one.title,
      channel: one.channel === null ? "" : (channels.get(one.channel) ?? one.channel),
      status: one.done === true ? "done" : one.building ? "writing" : one.sharing ? "sharing" : one.proposalsCount > 0 ? `${one.status} (${one.proposalsCount} prop.)` : one.status,
      ...(showWhere ? { where: one.here === false ? (one.holder ? `cloud (${one.holder})` : "cloud") : "here" } : {}),
      review: one.reviewUrl ?? "",
      changed: ago(one.updatedAt),
    })),
    showWhere ? ["short", "title", "channel", "status", "where", "review", "changed", "id"] : ["short", "title", "channel", "status", "review", "changed", "id"],
    ["title", "review", "id", "channel", ...(showWhere ? ["where"] : [])],
    room,
    ["id", "changed", "review"],
  );
}

interface ScriptVersion {
  id: string;
  at: number;
  author: string;
  summary: string;
  restored?: number;
}

const AUTHORS: Record<string, string> = { you: "the producer", claude: "Writer", edit: "the edit", before: "as it was", kept: "kept" };

/** `edit script versions`: newest first, a line each, with the command that brings one back. */
export function versionsText(versions: readonly ScriptVersion[], short: string, room = width()): string {
  if (versions.length === 0) return "No saved versions yet";
  const rows = [...versions].sort((a, b) => b.at - a.at).map((one) => ({ version: one.id, changed: ago(one.at), by: AUTHORS[one.author] ?? one.author, what: one.summary }));
  return `${table(rows, ["version", "changed", "by", "what"], ["what"], room)}\nBring one back: edit script restore ${short} <version>`;
}

/** Formats pending proposals with before → after and the accept command. */
export function proposalsText(script: ScriptDetail, short = shortId(script.id)): string {
  const list = script.proposals ?? [];
  if (list.length === 0) return "No pending proposals";
  const byClip = new Map((script.clips ?? []).map((c) => [c.id, (c.narration ?? "").trim()]));
  const lines = list.map((p) => {
    const before = (p.before ?? byClip.get(p.cutIn) ?? "").replace(/\s+/gu, " ").trim();
    const after = p.after.replace(/\s+/gu, " ").trim();
    return `  ${p.id}\n    before: ${before || "(empty)"}\n    after:  ${after}`;
  });
  return [`Pending proposals (${list.length}):`, ...lines, `Accept all: edit script proposals ${short} accept  (or: reject, or pass specific proposal ids)`].join("\n");
}

/** Formats `edit script <id>` summary. */
export function scriptDetailText(script: ScriptDetail, build: BuildInfo | null, ref: WriterScriptRef, channels = new Map<string, string>()): string {
  const short = shortId(script.id);
  const lines = [
    `${script.title} · ${short} · ${script.id}`,
    // Its channel by name with its id (#64), as edit project says it.
    `Channel ${channelWords(script.channel, channels)} · status ${script.status}${script.stage ? ` (${script.stage})` : ""} · rev ${script.revision}${script.durationMs === undefined ? "" : ` · footage ${clock(script.durationMs)}`}`,
  ];
  if (script.review) lines.push(`Review: ${script.review.url} (v${script.review.version})`);
  else lines.push("Review: not shared yet (edit script share)");
  if (ref.editProject) lines.push(`Edit project: ${ref.editProject.name} (${ref.editProject.short} · ${ref.editProject.id})`);
  if (script.sharing) lines.push(`Sharing: ${script.sharing.stage ?? "under way"}`);
  if (script.previewUp !== undefined) lines.push(`Preview: not in the cloud yet, ${script.previewUp}`);
  if (build?.running) lines.push(`Working: ${build.stage || "running"}`);
  else if (build?.error) lines.push(`Last run failed: ${build.error}`);
  else if (build?.report) lines.push(`Last report: ${build.report.replace(/\s+/gu, " ").slice(0, 240)}`);
  if ((script.proposals ?? []).length > 0) lines.push("", proposalsText(script, short));
  return lines.join("\n");
}

/** Formats `edit script <id> --outline`. */
export function outlineText(outline: OutlineFootage | OutlineCommentary, room = width()): string {
  if (outline.commentary) {
    const lines = [`${outline.title} (${outline.short}) — commentary outline`];
    for (const sec of outline.sections) {
      lines.push("", `## ${sec.index}. ${sec.heading}`);
      for (const p of sec.paragraphs) {
        lines.push(`  p${p.index} (${p.words} words${p.clips > 0 ? `, ${p.clips} clips` : ""}): ${clip(p.text.replace(/\s+/gu, " "), Math.max(40, room - 28))}`);
      }
    }
    return lines.join("\n");
  }
  const lines = [`${outline.title} (${outline.short}) — ${clock(outline.durationMs)} · ${outline.items.length} items`];
  for (const item of outline.items) {
    if (item.kind === "cut-in") {
      const text = item.narration === "" ? "(empty)" : `"${item.narration.replace(/\s+/gu, " ")}"`;
      lines.push(`  i${item.index}  cut-in [${item.role}]  ${clip(text, Math.max(40, room - 32))}`);
      if (item.proposal) lines.push(`       pending proposal (${item.proposal.id}): "${clip(item.proposal.after.replace(/\s+/gu, " "), Math.max(40, room - 36))}"`);
    } else {
      const len = `${(item.durationMs / 1000).toFixed(1)}s`;
      const part = item.part ? ` · ${clip(item.part, 24)}` : "";
      const words = item.words === "" ? "(no words)" : `"${item.words.replace(/\s+/gu, " ")}"`;
      lines.push(`  i${item.index}  clip [${clock(item.startMs)}–${clock(item.endMs)}, ${len}${part}] (${item.wordCount}w)  ${clip(words, Math.max(32, room - 48))}`);
    }
    for (const note of item.notes) lines.push(`       note: ${note}`);
  }
  return lines.join("\n");
}


/** Reads a timeout flag, as revise/share do. */
function timeoutOf(text: string | undefined): number | null {
  if (text === undefined) return null;
  const ms = duration(text);
  if (ms === null) throw new Error(`--timeout ${text}: say it as 2h, 90m, 1h30m or 45s`);
  return ms;
}

/** The channel a new script goes on: `--channel`, else the card's own, else the channel a new project would pick. */
async function channelForNew(givenName: string | undefined, cardChannel: string | null): Promise<Channel> {
  const [{ channels }, { projects }] = await Promise.all([
    api<{ channels: Channel[] }>("GET", "/api/channels"),
    api<{ projects: { id: string; channel: string | null }[] }>("GET", "/api/host/projects"),
  ]);
  if (givenName !== undefined) return channelNamed(givenName, channels);
  if (cardChannel !== null) {
    const found = channels.find((one) => one.key === cardChannel);
    if (found !== undefined) return found;
  }
  const picked = defaultChannel(channels, projects);
  if (picked === null) throw new Error("Choose a channel with --channel.");
  return picked.channel;
}

/** Runs `edit scripts` or `edit script …` (`args[0]` is `scripts` or `script`). */
export async function run(args: string[]): Promise<void> {
  const [command, ...rest] = args;
  const given = flags(rest);
  if (command === "scripts") {
    if (wantHelp(given)) {
      console.log(SCRIPTS_USAGE);
      return;
    }
    checkFlags(given, ["all"], SCRIPTS_USAGE);
    if (given.rest.length > 0) throw new Error(SCRIPTS_USAGE);
    const listUrl = given.has("all") ? "/api/host/writer-scripts?all=1" : "/api/host/writer-scripts";
    const [{ scripts }, doneKeys] = await Promise.all([api<{ scripts: WriterScriptRef[] }>("GET", listUrl), import("./cli_done.ts").then((own) => own.doneKeys())]);
    const rows = scripts.map((one) => ({ ...one, done: doneKeys.has(`script:${one.id}`) || (one.editProject !== null && doneKeys.has(`edit:${one.editProject.id}`)) }));
    console.log(given.json ? JSON.stringify(rows, null, 2) : scriptsTable(rows, width(), await channelNames()));
    return;
  }
  if (wantHelp(given)) {
    console.log(SCRIPT_USAGE);
    return;
  }
  const [first, ...more] = given.rest;
  if (first === undefined) throw new Error(SCRIPT_USAGE);

  if (first === "pull") {
    checkFlags(given, [], SCRIPT_USAGE);
    const ref = more.join(" ").trim();
    if (ref === "") throw new Error("usage: edit script pull <id|title|review link> [--json]");
    const pulled = await api<WriterScriptRef>("POST", "/api/host/writer-scripts/pull", { ref });
    console.log(given.json ? JSON.stringify(pulled, null, 2) : `${pulled.title} (${pulled.short}): pulled to this machine (${pulled.id}).`);
    return;
  }

  if (first === "new") {
    checkFlags(given, ["channel", "title", "note", "wait", "timeout", "notify"], SCRIPT_USAGE);
    const inputs = more.filter((one) => one.trim() !== "");
    if (inputs.length === 0) throw new Error("usage: edit script new <youtube|drive|trello url…> [--channel <name>] [--title <title>] [--note <note>] [--wait]");
    const trelloInput = inputs.find((one) => one.includes("trello.com/c/"));
    let cardChannel: string | null = null;
    let cardUrl: string | undefined;
    let peek: TrelloCardForScript | undefined;
    peek = trelloInput === undefined ? undefined : await readTrelloCard(trelloInput);
    if (peek !== undefined) {
      // Read once: its channel picks the channel here, and startWriterScript reuses the same read.
      cardChannel = channelFromCard(peek);
      cardUrl = peek.url;
    }
    const channel = await channelForNew(given.get("channel"), cardChannel);
    const started = await startWriterScript(inputs, { channel: channel.key, oneCase: channel.compilation === false, title: given.get("title"), note: given.get("note"), ...(peek === undefined ? {} : { card: peek }) });
    const short = shortId(started.script.id);
    if (!given.has("wait")) {
      console.log(
        given.json
          ? JSON.stringify({ script: started.script.id, short, title: started.script.title, channel: channel.key, trello: started.card?.url ?? cardUrl ?? null }, null, 2)
          : `${started.script.title} (${short}): Writer script started on ${channel.title}. Follow with: edit wait script ${short}`,
      );
      return;
    }
    const code = await waitAndSay({ what: "script", script: started.script.id }, { name: started.script.title, timeoutMs: timeoutOf(given.get("timeout")), notify: given.has("notify"), json: given.json });
    if (code !== 0) process.exit(code);
    return;
  }

  if (first === "build") {
    checkFlags(given, ["note", "no-review", "wait", "timeout", "notify"], SCRIPT_USAGE);
    const [ref] = more;
    if (ref === undefined || more.length > 1) throw new Error("usage: edit script build <id|review link> [--note <note>] [--no-review] [--wait]");
    const found = await resolveWriterScript(ref);
    const started = await api<BuildInfo>("POST", `/api/writer/scripts/${encodeURIComponent(found.id)}/build`, { note: given.get("note") ?? "", review: !given.has("no-review") });
    if (!given.has("wait")) {
      console.log(given.json ? JSON.stringify({ script: found.id, short: found.short, status: started }, null, 2) : `${found.title} (${found.short}): build started (${started.stage ?? "running"}). Follow with: edit wait script ${found.short}`);
      return;
    }
    const code = await waitAndSay({ what: "script", script: found.id }, { name: found.title, timeoutMs: timeoutOf(given.get("timeout")), notify: given.has("notify"), json: given.json });
    if (code !== 0) process.exit(code);
    return;
  }

  if (first === "revise") {
    checkFlags(given, ["wait", "timeout", "notify"], SCRIPT_USAGE);
    const [ref, ...words] = more;
    if (ref === undefined || words.length === 0) throw new Error('usage: edit script revise <id|review link> "<request>" [--wait] [--timeout 1h] [--notify]');
    const found = await resolveWriterScript(ref);
    const before = await api<ScriptDetail>("GET", `/api/writer/scripts/${encodeURIComponent(found.id)}`);
    if (needsFirstBuild(before)) throw new Error(`${found.title} (${found.short}) hasn't finished its first build. Run: edit script build ${found.short}`);
    const started = await api<BuildInfo>("POST", `/api/writer/scripts/${encodeURIComponent(found.id)}/revise`, { request: words.join(" ") });
    if (!given.has("wait")) {
      console.log(given.json ? JSON.stringify({ script: found.id, short: found.short, status: started }, null, 2) : `${found.title} (${found.short}): revision started (${started.stage ?? "running"}). Follow with: edit wait script ${found.short}`);
      return;
    }
    const timeoutText = given.get("timeout");
    const timeoutMs = timeoutText === undefined ? null : duration(timeoutText);
    if (timeoutMs === null && timeoutText !== undefined) throw new Error(`--timeout ${timeoutText}: say it as 2h, 90m, 1h30m or 45s`);
    const code = await waitAndSay({ what: "script", script: found.id }, { name: found.title, timeoutMs, notify: given.has("notify"), json: given.json });
    if (code !== 0) process.exit(code);
    if (!given.json) {
      const after = await api<ScriptDetail>("GET", `/api/writer/scripts/${encodeURIComponent(found.id)}`).catch(() => null);
      if (after !== null && (after.proposals ?? []).length > 0) console.log(`\n${proposalsText(after, found.short)}`);
    }
    return;
  }

  if (first === "proposals") {
    checkFlags(given, [], SCRIPT_USAGE);
    const [ref, action, ...pids] = more;
    if (ref === undefined) throw new Error("usage: edit script proposals <id|review link> [accept|reject] [<pid>…]");
    const found = await resolveWriterScript(ref);
    const detail = await api<ScriptDetail>("GET", `/api/writer/scripts/${encodeURIComponent(found.id)}`);
    const pending = detail.proposals ?? [];
    if (action === undefined) {
      console.log(given.json ? JSON.stringify({ script: found.id, revision: detail.revision, proposals: pending }, null, 2) : proposalsText(detail, found.short));
      return;
    }
    if (action !== "accept" && action !== "reject") throw new Error(`action must be accept or reject, not "${action}"`);
    if (pending.length === 0) {
      console.log(given.json ? JSON.stringify({ script: found.id, revision: detail.revision, resolved: 0 }, null, 2) : `${found.title} (${found.short}): no pending proposals`);
      return;
    }
    const chosen = pids.length > 0 ? pids : pending.map((p) => p.id);
    const updated = await api<ScriptDetail>("POST", `/api/writer/scripts/${encodeURIComponent(found.id)}/proposals`, {
      revision: detail.revision,
      proposals: chosen,
      accept: action === "accept",
    });
    console.log(
      given.json
        ? JSON.stringify({ script: found.id, action, count: chosen.length, revision: updated.revision, remaining: (updated.proposals ?? []).length }, null, 2)
        : `${found.title} (${found.short}): ${action === "accept" ? "accepted" : "rejected"} ${chosen.length} proposal${chosen.length === 1 ? "" : "s"} (rev ${updated.revision}; ${(updated.proposals ?? []).length} left)`,
    );
    return;
  }

  if (first === "versions") {
    checkFlags(given, [], SCRIPT_USAGE);
    const [ref] = more;
    if (ref === undefined || more.length > 1) throw new Error("usage: edit script versions <id|review link>");
    const found = await resolveWriterScript(ref);
    const versions = await api<ScriptVersion[]>("GET", `/api/writer/scripts/${encodeURIComponent(found.id)}/versions`);
    console.log(given.json ? JSON.stringify({ script: found.id, versions }, null, 2) : `${found.title} (${found.short})\n${versionsText(versions, found.short)}`);
    return;
  }

  if (first === "restore") {
    checkFlags(given, [], SCRIPT_USAGE);
    const [ref, version] = more;
    if (ref === undefined || version === undefined || more.length > 2) throw new Error("usage: edit script restore <id|review link> <version>");
    const found = await resolveWriterScript(ref);
    const [detail, versions] = await Promise.all([
      api<ScriptDetail>("GET", `/api/writer/scripts/${encodeURIComponent(found.id)}`),
      api<ScriptVersion[]>("GET", `/api/writer/scripts/${encodeURIComponent(found.id)}/versions`),
    ]);
    const chosen = versions.find((one) => one.id === version);
    if (chosen === undefined) throw new Error(`${found.title} (${found.short}) has no version ${version}. See them with: edit script versions ${found.short}`);
    const restored = await api<ScriptDetail>("POST", `/api/writer/scripts/${encodeURIComponent(found.id)}/versions/${encodeURIComponent(version)}/restore`, { revision: detail.revision });
    console.log(
      given.json
        ? JSON.stringify({ script: found.id, restored: version, revision: restored.revision, clips: (restored.clips ?? []).length }, null, 2)
        : `${found.title} (${found.short}): restored the version saved ${ago(chosen.at)} ago (${(restored.clips ?? []).length} clips, rev ${restored.revision})`,
    );
    return;
  }

  if (first === "share") {
    checkFlags(given, ["wait", "timeout", "notify"], SCRIPT_USAGE);
    const [ref] = more;
    if (ref === undefined || more.length > 1) throw new Error("usage: edit script share <id|review link> [--wait] [--timeout 1h] [--notify]");
    const found = await resolveWriterScript(ref);
    const started = await api<ScriptDetail>("POST", `/api/writer/scripts/${encodeURIComponent(found.id)}/share`, {});
    if (!given.has("wait")) {
      const words = started.sharing
        ? `${found.title} (${found.short}): sharing (${started.sharing}). Follow with: edit wait script ${found.short}`
        : started.review
          ? `${found.title} (${found.short}): shared ${started.review.url} (v${started.review.version})`
          : `${found.title} (${found.short}): share started`;
      console.log(given.json ? JSON.stringify({ script: found.id, short: found.short, review: started.review ?? null, sharing: started.sharing ?? null }, null, 2) : words);
      return;
    }
    if (!started.sharing && started.review) {
      console.log(given.json ? JSON.stringify({ script: found.id, url: started.review.url, version: started.review.version }, null, 2) : `${started.review.url} v${started.review.version}`);
      return;
    }
    const timeoutText = given.get("timeout");
    const timeoutMs = timeoutText === undefined ? null : duration(timeoutText);
    if (timeoutMs === null && timeoutText !== undefined) throw new Error(`--timeout ${timeoutText}: say it as 2h, 90m, 1h30m or 45s`);
    const code = await waitAndSay({ what: "script", script: found.id }, { name: found.title, timeoutMs, notify: given.has("notify"), json: given.json });
    if (code !== 0) process.exit(code);
    return;
  }

  // `edit script <id|review link> [--outline]`
  checkFlags(given, ["outline"], SCRIPT_USAGE);
  if (more.length > 0) throw new Error(SCRIPT_USAGE);
  const found = await resolveWriterScript(first);
  if (given.has("outline")) {
    const outline = await api<OutlineFootage | OutlineCommentary>("GET", `/api/host/writer-scripts/${encodeURIComponent(found.id)}/outline`);
    console.log(given.json ? JSON.stringify(outline, null, 2) : outlineText(outline));
    return;
  }
  const [detail, build] = await Promise.all([
    api<ScriptDetail>("GET", `/api/writer/scripts/${encodeURIComponent(found.id)}`),
    api<BuildInfo | null>("GET", `/api/writer/scripts/${encodeURIComponent(found.id)}/build`).catch(() => null),
  ]);
  console.log(given.json ? JSON.stringify({ ...detail, build, editProject: found.editProject }, null, 2) : scriptDetailText(detail, build, found, await channelNames()));
}
