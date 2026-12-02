// `edit feedback`: a project's review notes from a shell (#36, Dec 1: reading them took `pull_feedback` over MCP,
// which set a $75 agent turn going, and marking one done took MCP JSON by hand).
//
//   edit feedback <project|review link>          its notes, read only (nothing is taken, no agent starts): where each
//                                                is in the edit now, the footage there, who said what, how it stands
//   edit feedback done <note> "<summary>"        fixed: what changed for it (the agent's feedback_done)
//   edit feedback unfixed <note> "<reason>"      left open, saying why (feedback_unfixed)
//   edit feedback answer <note> "<answer>"       a question answered (feedback_answer)
//
// A note is its id as listed (a review note's, or app:<id> for the team's own notes in Edit); the project is found
// from it when this machine has heard the review, else given with --project.

import { api, flags, resolveProject } from "./cli_client.ts";
import { callTool } from "./cli_stills.ts";

type Note = { id: string; on: "review" | "app"; at: number | null; clip: string | null; author: string; text: string; status: string; replies: { author: string; text: string }[]; fix: string | null };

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
  const head = `${note.at === null ? "    " : clock(note.at).padStart(5)}  ${note.id}  ${note.clip === null ? "" : `${note.clip.slice(0, 28)}  `}`;
  const said = `${note.author === "" ? "" : `${note.author}: `}${note.text.replace(/\s+/gu, " ")}${note.replies.length > 0 ? ` (+${note.replies.length} repl${note.replies.length === 1 ? "y" : "ies"})` : ""}`;
  const room = Math.max(16, width - head.length);
  const status = note.status.replace(/\s+/gu, " ");
  // The words take up to two thirds of what's left; the status what remains of it, and never less than "[left open: …]".
  const words = Math.min(said.length, Math.ceil(room * (2 / 3)));
  const statusRoom = Math.max(16, room - words);
  const tail = status.length + 4 <= statusRoom ? `  [${status}]` : `  [${status.slice(0, statusRoom - 5).trimEnd()}…]`;
  const left = Math.max(10, room - tail.length);
  return `${head}${said.length > left ? `${said.slice(0, left - 1)}…` : said}${tail}`;
}

const ACTIONS = { done: ["feedback_done", "summary"], unfixed: ["feedback_unfixed", "reason"], answer: ["feedback_answer", "answer"] } as const;

/** `edit feedback …` (`args` after the command's name). */
export async function run(args: string[]): Promise<void> {
  const given = flags(args);
  const [first, ...rest] = given.rest;
  if (first === undefined) throw new Error('usage: edit feedback <project> | edit feedback done|unfixed|answer <note> "<words>" [--project <p>]');
  if (first in ACTIONS) {
    const [tool, key] = ACTIONS[first as keyof typeof ACTIONS];
    const [note, ...words] = rest;
    if (note === undefined || words.length === 0) throw new Error(`usage: edit feedback ${first} <note> "<${key}>" [--project <p>]`);
    const scope = given.get("project");
    let project: string;
    let id = note;
    if (scope !== undefined) project = (await resolveProject(scope)).id;
    else if (note.startsWith("app:")) throw new Error("a note of the team's own in Edit needs its project: --project <p>");
    else ({ id: project, note: id } = await api<{ id: string; note: string }>("GET", `/api/host/note-project?note=${encodeURIComponent(note)}`));
    const parts = await callTool(tool, { project_id: project, note: id, [key]: words.join(" ") }, project);
    const said = parts.map((part) => part.text ?? "").join("\n").trim();
    console.log(given.json ? JSON.stringify({ note: id, project, said }, null, 2) : said || "done");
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
