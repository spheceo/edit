// `edit feedback`: a project's review notes from a shell (#36, Dec 1: reading them took `pull_feedback` over MCP,
// which set a $75 agent turn going, and marking one done took MCP JSON by hand).
//
//   edit feedback <project|review link>          its notes, read only (nothing is taken, no agent starts): where each
//                                                is in the edit now, the footage there, who said what, how it stands
//   edit feedback done <note> "<summary>"        fixed: what changed for it (the agent's feedback_done); one done already
//                                                is refused, saying its summary, unless --replace (#112), and one that
//                                                reads as a rule for every video says to teach it (#105)
//   edit feedback unfixed <note> "<reason>"      left open, saying why (feedback_unfixed)
//   edit feedback answer <note> "<answer>"       a question answered (feedback_answer)
//
// A note is its id as listed (the start of a review note's, or app:<id> for the team's own notes in Edit); the project is found
// from it when this machine has heard the review, else given with --project.

import { api, checkFlags, flags, resolveProject, resolveWriterScript, wantHelp, type WriterScriptRef } from "./cli_client.ts";
import { callTool } from "./cli_stills.ts";

const USAGE = `usage:
  edit feedback <project|writer script|review link> [--wait [--idle 30m] [--open] [--timeout 8h] [--notify] [--then '<cmd>'] [--detach]] [--json]
  edit feedback done|unfixed|answer <note> "<words>" [--project <p>] [--replace] [--json]`;

interface WriterNote {
  id: string;
  version: number;
  author: string;
  text: string;
  quote: string | null;
  blockId: string | null;
  intent: string | null;
  replacement: string | null;
  status: string;
  fix: string | null;
  replies: { author: string; text: string }[];
}

/** One line for a Writer script review note (#50). */
export function writerNoteLine(note: WriterNote, width: number): string {
  const id = note.id.length > 12 ? note.id.slice(0, 10) : note.id;
  const head = `v${note.version}  ${id}  `;
  const quote = note.quote ? `on “${note.quote.replace(/\s+/gu, " ").slice(0, 32)}”: ` : "";
  const body = note.intent === "suggestion" && note.replacement !== null ? `${note.text ? `${note.text} → ` : "suggest: "}“${note.replacement}”` : note.text;
  const said = `${note.author === "" ? "" : `${note.author}: `}${quote}${body.replace(/\s+/gu, " ")}${note.replies.length > 0 ? ` (+${note.replies.length} repl${note.replies.length === 1 ? "y" : "ies"})` : ""}`;
  const tail = `  [${note.status}]`;
  const room = Math.max(16, width - head.length - tail.length);
  return `${head}${said.length > room ? `${said.slice(0, room - 1)}…` : said}${tail}`;
}

type Note = { id: string; on: "review" | "app"; at: number | null; clip: string | null; author: string; text: string; status: string; replies: { author: string; text: string }[]; fix: string | null; earlier?: { summary: string; at: number }[] };

/** 74 → "1:14". */
export function clock(seconds: number): string {
  const whole = Math.floor(seconds);
  const h = Math.floor(whole / 3600);
  const m = Math.floor((whole % 3600) / 60);
  const s = String(whole % 60).padStart(2, "0");
  return h > 0 ? `${h}:${String(m).padStart(2, "0")}:${s}` : `${m}:${s}`;
}

/** Whether a note is still to do: open on the review or in Edit, or left open with a reason (it stays open there). */
export function isOpen(note: Pick<Note, "status">): boolean {
  return note.status === "open" || note.status === "queued" || note.status.startsWith("left open");
}

/**
 * One line a note, cut to `width` columns: "0:14  abc123  Dave's bodycam  Marc: cut the pause here  [open]". What was
 * said always shows: a long status ("left open: <its reason>") is what's shortened (#41: the reason took the line's
 * width and the note's words were cut to nothing).
 */
export function noteLine(note: Note, width: number): string {
  // A review note by the start of its id, which `edit feedback done` takes as well (a unique start of six or more).
  const id = note.on === "review" && note.id.length > 12 ? note.id.slice(0, 10) : note.id;
  const head = `${note.at === null ? "    " : clock(note.at).padStart(5)}  ${id}  ${note.clip === null ? "" : `${note.clip.slice(0, 28)}  `}`;
  const said = `${note.author === "" ? "" : `${note.author}: `}${note.text.replace(/\s+/gu, " ")}${note.replies.length > 0 ? ` (+${note.replies.length} repl${note.replies.length === 1 ? "y" : "ies"})` : ""}`;
  const room = Math.max(16, width - head.length);
  const status = note.status.replace(/\s+/gu, " ");
  // The words come first; the status takes the rest, as much as it needs up to 30 columns ("[fixed here, not shared
  // yet]" whole) and more when the words leave it room: a reason is cut, never the words, unless the line is narrow.
  const need = status.length + 4;
  const words = Math.min(said.length, Math.max(10, room - Math.min(need, 30)));
  const statusRoom = Math.min(need, Math.max(16, room - words));
  const tail = status.length + 4 <= statusRoom ? `  [${status}]` : `  [${status.slice(0, statusRoom - 5).trimEnd()}…]`;
  const left = Math.max(10, room - tail.length);
  return `${head}${said.length > left ? `${said.slice(0, left - 1)}…` : said}${tail}`;
}

/** What marking a note said, in words: feedback_done answers JSON (how it stands, what changed, a warning), the others a line. */
export function saidLine(said: string): string {
  let value: unknown;
  try {
    value = JSON.parse(said);
  } catch {
    return said;
  }
  if (typeof value !== "object" || value === null) return said;
  const one = value as { note?: unknown; status?: unknown; changed?: unknown; warning?: unknown; check?: unknown; teach?: unknown };
  const changed = Array.isArray(one.changed) && one.changed.length > 0 ? ` (changed: ${one.changed.join(", ")})` : "";
  return [`${typeof one.note === "string" ? one.note : "the note"}: ${typeof one.status === "string" ? one.status : "done"}${changed}`, ...[one.warning, one.check, one.teach].filter((line): line is string => typeof line === "string")].join("\n");
}

const ACTIONS = { done: ["feedback_done", "summary"], unfixed: ["feedback_unfixed", "reason"], answer: ["feedback_answer", "answer"] } as const;

/** `edit feedback …` (`args` after the command's name). */
export async function run(args: string[]): Promise<void> {
  const given = flags(args);
  if (wantHelp(given)) {
    console.log(USAGE);
    return;
  }
  const [first, ...rest] = given.rest;
  if (first === undefined) throw new Error(USAGE);
  if (first in ACTIONS) {
    checkFlags(given, ["project", "replace"], USAGE);
    const [tool, key] = ACTIONS[first as keyof typeof ACTIONS];
    const [note, ...words] = rest;
    if (note === undefined || words.length === 0) throw new Error(`usage: edit feedback ${first} <note> "<${key}>" [--project <p>]`);
    const scope = given.get("project");
    let project: string;
    let id = note;
    if (scope !== undefined) project = (await resolveProject(scope)).id;
    else if (note.startsWith("app:")) throw new Error("a note of the team's own in Edit needs its project: --project <p>");
    else ({ id: project, note: id } = await api<{ id: string; note: string }>("GET", `/api/host/note-project?note=${encodeURIComponent(note)}`));
    const parts = await callTool(tool, { project_id: project, note: id, [key]: words.join(" "), ...(given.has("replace") ? { replace: true } : {}) }, project);
    const said = parts.map((part) => part.text ?? "").join("\n").trim();
    console.log(given.json ? JSON.stringify({ note: id, project, said }, null, 2) : saidLine(said) || "done");
    return;
  }
  checkFlags(given, ["wait", "idle", "open", "timeout", "since", "notify", "then", "detach"], USAGE);
  if (rest.length > 0) throw new Error(USAGE);
  // Shorthand for `edit wait feedback <id|link> [--idle 30m] ...`: waits until feedback arrives and settles quiet.
  if (given.has("wait")) {
    const { run: runWait } = await import("./cli_wait.ts");
    const forward = args.filter((a) => a !== "--wait");
    await runWait(["wait", "feedback", ...forward]);
    return;
  }
  // If `first` is a Writer script review link or Writer script id, show the Writer script's review notes (#50).
  const writer = await resolveWriterScript(first).catch(() => null);
  if (writer !== null && (/^https?:\/\/feedback\.[^/]+\/r\//iu.test(first.trim()) || writer.editProject === null)) {
    const { script: ref, notes } = await api<{ script: WriterScriptRef; notes: WriterNote[] }>("GET", `/api/host/writer-scripts/${encodeURIComponent(writer.id)}/feedback`);
    if (given.json) {
      console.log(JSON.stringify({ script: ref.id, title: ref.title, editProject: ref.editProject, notes }, null, 2));
      return;
    }
    const linked = ref.editProject ? ` · edit: ${ref.editProject.short}` : " · no edit yet (edit new starts one)";
    if (notes.length === 0) {
      console.log(`${ref.title} (${ref.short}, Writer script${linked}): no notes`);
      return;
    }
    const width = process.stdout.columns ?? 120;
    const open = notes.filter((n) => n.status !== "done").length;
    console.log(`${ref.title} (${ref.short}, Writer script${linked}): ${notes.length} note${notes.length === 1 ? "" : "s"}, ${open} open`);
    for (const note of notes) console.log(writerNoteLine(note, width));
    return;
  }
  const found = await resolveProject(first);
  const { notes } = await api<{ notes: Note[] }>("GET", `/api/host/projects/${encodeURIComponent(found.id)}/feedback`);
  if (given.json) {
    console.log(JSON.stringify({ project: found.id, notes }, null, 2));
    return;
  }
  if (notes.length === 0) {
    console.log(`${found.name} (${found.shortId}): no notes`);
    return;
  }
  const width = process.stdout.columns ?? 120;
  const open = notes.filter(isOpen).length;
  console.log(`${found.name} (${found.shortId}): ${notes.length} note${notes.length === 1 ? "" : "s"}, ${open} open`);
  for (const note of notes) console.log(noteLine(note, width));
}
