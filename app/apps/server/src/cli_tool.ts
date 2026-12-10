// `edit tool`, `edit brief`, `edit finish`, `edit frame` and `edit sheet`: the agent's MCP tools from a shell,
// through this machine's running Edit (its `/mcp`), for a person or an external agent (#27):
//
//   brief <id> [--skills]    the project's channel style, add-ons, memories, skills, open notes, effects_dir path,
//                            and operating instructions (get_project_brief)
//   finish <id>              run Edit's end-of-turn polish passes (stereo speech, house words, previews) and print
//                            the final audit (finish_edit)
//   tool --list              every tool and what it does (from this build's own list: no server needed), and the
//                            commands that read what the teaching tools keep (edit chat, edit lessons, edit channel)
//   tool <name> --help       its arguments, and an example call
//   tool <name> ['<json>'|@file|-]   a call; `--project <id>` pins it to a project. A picture it answers is a file: the one
//                            the server keeps for the agent (`<home>/cache/tool-pictures/…`), or `-o`'s (a file, or
//                            a folder to put each in)
//   frame <id> <time>        one frame as it exports (render_frame): 12.5 (seconds), 1:02.5, or 300f (a frame)
//   sheet <id> <start> <end> frames from start to end in one picture (contact_sheet), `-n` of them (default 12)
//
// A call waits its turn on a busy server (cli_client.ts), as long as the tool takes.

import { createHash } from "node:crypto";
import * as fs from "node:fs";
import { resolve } from "node:path";

import { api, checkFlags, flags, resolveProject, table, target, wantHelp } from "./cli_client.ts";
import { join, parent } from "./paths.ts";
import declared from "./mcp/tools.json" with { type: "json" };

interface Schema {
  type?: string;
  description?: string;
  enum?: unknown[];
  items?: Schema;
  properties?: Record<string, Schema>;
}

interface Declared {
  name: string;
  description: string;
  inputSchema: { properties?: Record<string, Schema>; required?: string[] };
}

const TOOLS = declared as unknown as Declared[];

type Part = { type: string; text?: string; mimeType?: string; data?: string };

type Flags = ReturnType<typeof flags>;

export async function run(args: string[]): Promise<void> {
  const [command, ...rest] = args;
  const given = flags(rest);
  try {
    if (command === "brief") return await brief(given);
    if (command === "finish") return await finish(given);
    if (command === "frame") return await frame(given);
    if (command === "sheet") return await sheet(given);
    return await tool(given);
  } catch (error) {
    console.error(`edit: ${error instanceof Error ? error.message : String(error)}`);
    process.exit(2);
  }
}

/** A tool's description, to its first sentence's end (the list's column). */
function firstLine(text: string, most = 100): string {
  const sentence = /^.*?[.!?](?=\s|$)/u.exec(text)?.[0] ?? text;
  return sentence.length > most ? `${sentence.slice(0, most - 1)}…` : sentence;
}

/** A value of `schema`'s type to show in an example. */
function sample(name: string, schema: Schema): unknown {
  if (schema.enum !== undefined && schema.enum.length > 0) return schema.enum[0];
  switch (schema.type) {
    case "number":
      return name === "end" ? 10 : name === "start" || name === "time" ? 2.5 : 1.5;
    case "integer":
      return name === "count" ? 12 : 1;
    case "boolean":
      return true;
    case "array":
      return schema.items === undefined ? [] : [sample(name, schema.items)];
    case "object":
      return Object.fromEntries(Object.entries(schema.properties ?? {}).map(([key, value]) => [key, sample(key, value)]));
    default:
      return `<${name}>`;
  }
}

/** An example call of `one`: its required arguments, else its first two (a project by `--project`). */
export function exampleOf(one: Declared): string {
  const properties = Object.entries(one.inputSchema.properties ?? {}).filter(([name]) => name !== "project_id");
  const required = one.inputSchema.required ?? [];
  const shown = required.length > 0 ? properties.filter(([name]) => required.includes(name)) : properties.slice(0, 2);
  const args = Object.fromEntries(shown.map(([name, schema]) => [name, sample(name, schema)]));
  const json = Object.keys(args).length === 0 ? "" : ` '${JSON.stringify(args)}'`;
  return `edit tool ${one.name}${json}${one.inputSchema.properties?.project_id !== undefined ? " --project <id>" : ""}`;
}

/**
 * What reads, from a shell, what a teaching tool keeps or changes (#42): its tool's help names the command, and the
 * list ends with them, so an agent checking what a channel is taught never calls a tool once per lesson.
 */
const READ_WITH: Record<string, string> = {
  remember: "edit lessons <channel> lists what's remembered; edit lessons <channel> <name> prints one; edit remember <project> … keeps one (--dry-run checks it first)",
  read_skill: "edit lessons <channel> lists the skills by name; edit lessons <channel> <name> prints one",
  library: "edit lessons <channel> lists its effects and sounds, put-away ones too",
  save_to_library: "edit lessons <channel> lists its effects and sounds, put-away ones too",
  archive_in_library: "edit lessons <channel> lists what's put away",
  draft_teaching: "edit lessons <project> shows its pending draft and what was asked of it",
  teach_drafted: "edit lessons <project> shows its pending draft; edit lessons check <project> what's still untaught",
};

/** The list's last lines: reading what's taught without a tool. */
export const LIST_FOOTER = "\nTo read, not change: edit chat <project> --teaching (what its agent kept), edit lessons <channel|project> (what's taught), edit lessons check <project>, edit channel <name>. To teach: edit remember <project> <name> \"<lesson>\" --reason \"<their words>\"";

/** `edit tool <name> --help`: what it does, its arguments, an example. */
export function helpOf(one: Declared): string {
  const properties = Object.entries(one.inputSchema.properties ?? {});
  const required = one.inputSchema.required ?? [];
  const typeOf = (schema: Schema): string => (schema.enum !== undefined ? schema.enum.map((value) => JSON.stringify(value)).join("|") : schema.type === "array" ? `${schema.items?.type ?? "any"}[]` : (schema.type ?? "any"));
  const rows = properties.map(([name, schema]) => ({
    argument: `${name}${required.includes(name) ? "" : "?"}`,
    type: typeOf(schema),
    what: name === "project_id" ? "The project (or --project <id>)." : (schema.description ?? ""),
  }));
  return [`${one.name}: ${one.description}`, "", rows.length === 0 ? "No arguments." : table(rows, ["argument", "type", "what"], ["what", "type"]), "", `Example: ${exampleOf(one)}`, ...(READ_WITH[one.name] === undefined ? [] : [`To read it: ${READ_WITH[one.name]}`])].join("\n");
}

const TOOL_USAGE = "usage: edit tool <name> ['<json>'] [--project <id>] [-o <file>], edit tool <name> --help, or edit tool --list";
const BRIEF_USAGE = "usage: edit brief <project> [--skills] [--json]";
const FINISH_USAGE = "usage: edit finish <project> [--json]";
const FRAME_USAGE = "usage: edit frame <project> <time> [--watermark] [-o <file>] (time: 12.5 seconds, 1:02.5, or 300f for a frame)";
const SHEET_USAGE = "usage: edit sheet <project> <start> <end> [-n 12] [-o <file>] (seconds, or 1:02.5)";

async function tool(given: Flags): Promise<void> {
  const [name, json] = given.rest;
  if (given.has("list") || name === "help" || name === "list") {
    checkFlags(given, ["list"], TOOL_USAGE);
    const rows = TOOLS.map((one) => ({ name: one.name, what: firstLine(one.description) }));
    console.log(given.json ? JSON.stringify(TOOLS.map((one) => ({ name: one.name, description: one.description })), null, 2) : `${table(rows, ["name", "what"], ["what"])}\n${LIST_FOOTER}`);
    return;
  }
  if (name === undefined) {
    if (wantHelp(given)) {
      console.log(TOOL_USAGE);
      return;
    }
    throw new Error(TOOL_USAGE);
  }
  const one = TOOLS.find((candidate) => candidate.name === name);
  if (wantHelp(given)) {
    if (one === undefined) throw new Error(`no tool ${name} (edit tool --list lists them)`);
    console.log(given.json ? JSON.stringify(one, null, 2) : helpOf(one));
    return;
  }
  checkFlags(given, ["project", "o", "out"], TOOL_USAGE);
  let args: Record<string, unknown> = {};
  if (json !== undefined) {
    const text = json === "-" ? await Bun.stdin.text() : json.startsWith("@") ? fs.readFileSync(json.slice(1), "utf8") : json;
    try {
      args = JSON.parse(text) as Record<string, unknown>;
    } catch (error) {
      throw new Error(`the tool's arguments aren't JSON: ${error instanceof Error ? error.message : String(error)}${one === undefined ? "" : `\n\n${helpOf(one)}`}`);
    }
  }
  const scope = given.get("project");
  const project = scope === undefined ? null : (await resolveProject(scope)).id;
  await call(given, name, args, project);
}

interface BriefPayload {
  agent_running?: { since: string; why: string };
  project: {
    id: string;
    short_id: string;
    name: string;
    style: string;
    settings: { width: number; height: number; fps: number; ntsc?: boolean };
    rev: number;
  };
  channel: { key: string; name: string; group: string | null } | null;
  effects_dir: string;
  open_notes: { id: string; status: string; frame: number; end_frame: number | null; text: string; by: string | null }[];
  skills: { name: string; scope: string; note: string; text?: string }[];
  instructions: string;
  workflow: string[];
}

interface FinishPayload {
  rev: number;
  stereo_clips_fixed: number;
  house_words: { narration: number; sound: number; starred: number; line: string } | null;
  audit: { issues?: { kind?: string; detail?: string; at?: string }[]; audit_pending?: boolean; [key: string]: unknown };
}

/** Calls `name` on `/mcp` and returns its parsed JSON text payload, exiting 1 on refusal. */
async function callJson<T>(name: string, args: Record<string, unknown>, project: string | null): Promise<{ data: T; extra: string[] }> {
  const answer = await api<{ result?: { content?: Part[]; isError?: boolean }; error?: { message?: string } }>(
    "POST",
    `/mcp${project === null ? "" : `?project=${encodeURIComponent(project)}`}`,
    { jsonrpc: "2.0", id: 1, method: "tools/call", params: { name, arguments: args } },
  );
  if (answer.error !== undefined) throw new Error(answer.error.message ?? "the tool call failed");
  const result = answer.result ?? {};
  const texts = (result.content ?? []).filter((part) => part.type === "text").map((part) => part.text ?? "");
  if (result.isError === true) {
    console.error(texts.at(-1) ?? `${name} failed`);
    process.exit(1);
  }
  const first = texts[0];
  if (first === undefined) throw new Error(`${name} returned no content`);
  return { data: JSON.parse(first) as T, extra: texts.slice(1) };
}

/** Human- and agent-readable output for `edit brief <project>`. */
export function formatBrief(brief: BriefPayload): string {
  const lines: string[] = [
    `# Edit Project Brief: ${brief.project.name}`,
    `Project: ${brief.project.id} (${brief.project.short_id}) · rev ${brief.project.rev} · ${brief.project.settings.width}x${brief.project.settings.height}`,
    ...(brief.channel === null
      ? ["Channel: none (unassigned project)"]
      : [`Channel: ${brief.channel.name} (${brief.channel.key}${brief.channel.group ? `, group ${brief.channel.group}` : ""})`]),
    `Effects directory: ${brief.effects_dir}`,
  ];
  if (brief.agent_running !== undefined) {
    lines.push(`Warning: Edit's own agent is running on this project (${brief.agent_running.why}, since ${brief.agent_running.since}).`);
  }
  if (brief.open_notes.length > 0) {
    lines.push("", "## Open In-App Notes");
    for (const note of brief.open_notes) {
      const span = note.end_frame !== null ? `${note.frame}–${note.end_frame}f` : `${note.frame}f`;
      lines.push(`- [${note.id}] (${note.status}, ${span}${note.by ? `, ${note.by}` : ""}): ${note.text}`);
    }
  }
  lines.push("", brief.instructions);
  const fullSkills = brief.skills.filter((skill) => typeof skill.text === "string" && skill.text !== "");
  if (fullSkills.length > 0) {
    lines.push("", "## Channel Skills (full text)");
    for (const skill of fullSkills) {
      lines.push("", `### ${skill.name} (${skill.scope})`, skill.text!);
    }
  }
  lines.push("", "## Workflow", ...brief.workflow);
  return lines.join("\n");
}

/** `edit brief <id> [--skills]`. */
async function brief(given: Flags): Promise<void> {
  if (wantHelp(given)) {
    console.log(BRIEF_USAGE);
    return;
  }
  checkFlags(given, ["skills"], BRIEF_USAGE);
  const [query] = given.rest;
  if (query === undefined) throw new Error(BRIEF_USAGE);
  const { id } = await resolveProject(query);
  const { data } = await callJson<BriefPayload>(
    "get_project_brief",
    { project_id: id, ...(given.has("skills") ? { include_skills: true } : {}) },
    null,
  );
  if (given.json) console.log(JSON.stringify(data, null, 2));
  else console.log(formatBrief(data));
}

/** Human-readable output for `edit finish <project>`. */
export function formatFinish(projectId: string, finish: FinishPayload): string {
  const issues = Array.isArray(finish.audit?.issues) ? finish.audit.issues : [];
  const auditLine =
    finish.audit?.audit_pending === true
      ? `pending (${issues.length} issue(s) so far)`
      : issues.length === 0
        ? "clean"
        : `${issues.length} issue(s) remaining`;
  const lines = [
    `Finished ${projectId} (rev ${finish.rev})`,
    `- Stereo speech routing: ${finish.stereo_clips_fixed === 0 ? "no changes" : `${finish.stereo_clips_fixed} clip(s) fixed`}`,
    `- House words: ${finish.house_words === null ? "no changes" : finish.house_words.line}`,
    `- Audit: ${auditLine}`,
  ];
  for (const issue of issues.slice(0, 10)) {
    const label = [issue.kind, issue.at].filter((one) => typeof one === "string" && one !== "").join(" @ ");
    lines.push(`  - ${label === "" ? "" : `${label}: `}${issue.detail ?? JSON.stringify(issue)}`);
  }
  if (issues.length > 10) lines.push(`  … and ${issues.length - 10} more (--json for full audit)`);
  return lines.join("\n");
}

/** `edit finish <id>`. */
async function finish(given: Flags): Promise<void> {
  if (wantHelp(given)) {
    console.log(FINISH_USAGE);
    return;
  }
  checkFlags(given, [], FINISH_USAGE);
  const [query] = given.rest;
  if (query === undefined) throw new Error(FINISH_USAGE);
  const { id } = await resolveProject(query);
  const { data, extra } = await callJson<FinishPayload>("finish_edit", { project_id: id }, null);
  if (given.json) console.log(JSON.stringify(data, null, 2));
  else console.log([formatFinish(id, data), ...extra].join("\n"));
}

/** `edit frame <id> <time>`. */
async function frame(given: Flags): Promise<void> {
  if (wantHelp(given)) {
    console.log(FRAME_USAGE);
    return;
  }
  checkFlags(given, ["o", "out", "watermark"], FRAME_USAGE);
  const [query, at] = given.rest;
  if (query === undefined || at === undefined) throw new Error(FRAME_USAGE);
  const { id } = await resolveProject(query);
  const frameNumber = /^(?:f(\d+)|(\d+)f)$/iu.exec(at);
  const where = frameNumber !== null ? { frame: Number(frameNumber[1] ?? frameNumber[2]) } : { time: seconds(at) };
  await call(given, "render_frame", { project_id: id, ...where, ...(given.has("watermark") ? { watermark: true } : {}) }, null);
}

/** `edit sheet <id> <start> <end>`. */
async function sheet(given: Flags): Promise<void> {
  if (wantHelp(given)) {
    console.log(SHEET_USAGE);
    return;
  }
  checkFlags(given, ["n", "count", "o", "out"], SHEET_USAGE);
  const [query, from, to] = given.rest;
  if (query === undefined || from === undefined || to === undefined) throw new Error(SHEET_USAGE);
  const { id } = await resolveProject(query);
  const count = given.get("n") ?? given.get("--n") ?? given.get("count");
  if (count !== undefined && !/^\d+$/u.test(count)) throw new Error("-n is how many frames: a number");
  await call(given, "contact_sheet", { project_id: id, start: seconds(from), end: seconds(to), ...(count === undefined ? {} : { count: Number(count) }) }, null);
}

/** "12.5", "1:02.5" or "1:02:03" as seconds. */
export function seconds(text: string): number {
  const parts = text.replace(/s$/u, "").split(":");
  if (parts.length > 3 || !parts.every((part) => /^\d+(?:\.\d+)?$/u.test(part))) throw new Error(`"${text}" isn't a time: 12.5 (seconds), 1:02.5 or 1:02:03`);
  return parts.reduce((total, part) => total * 60 + Number(part), 0);
}

/** Calls tool `name` and prints its answer: its words, and each picture as a file's path. Exit 1 when it refused. */
async function call(given: Flags, name: string, args: Record<string, unknown>, project: string | null): Promise<void> {
  const answer = await api<{ result?: { content?: Part[]; isError?: boolean }; error?: { message?: string } }>(
    "POST",
    `/mcp${project === null ? "" : `?project=${encodeURIComponent(project)}`}`,
    { jsonrpc: "2.0", id: 1, method: "tools/call", params: { name, arguments: args } },
  );
  if (answer.error !== undefined) throw new Error(answer.error.message ?? "the tool call failed");
  const result = answer.result ?? {};
  const parts = pictureFiles(result.content ?? [], given.get("o") ?? given.get("out"));
  // A refusal's words as `error` too, so a script reads it without looking for it (a batch's: its summary, #109).
  const refusal = result.isError === true ? ((result.content ?? []).filter((part) => part.type === "text").at(-1)?.text ?? `${name} failed`) : null;
  if (given.json) console.log(JSON.stringify({ ...result, content: parts, ...(refusal === null ? {} : { error: refusal }) }, null, 2));
  else {
    // The server appends agent_running as its own JSON text part for outside clients. That's a warning about
    // the project, not the tool's answer: keep stdout to the answer itself and say the warning on stderr.
    const rows = parts.map((part) => (part.type === "text" ? (part.text ?? "") : part.type === "image" ? (part as { file: string }).file : `[${part.type}]`));
    const kept = rows.filter((row) => {
      try {
        const value = JSON.parse(row) as { agent_running?: { since?: unknown; why?: unknown } };
        if (value.agent_running !== undefined && Object.keys(value).length === 1) {
          console.error(`edit: Edit's own agent is running on this project (${value.agent_running.why ?? "a turn"}, since ${value.agent_running.since ?? "?"})`);
          return false;
        }
      } catch {
        // The tool's own words.
      }
      return true;
    });
    console.log(kept.join("\n"));
  }
  if (result.isError === true) process.exit(1);
}

/**
 * The answer with each picture as a file in place of its bytes: `out` (a second picture beside it as `name-2.jpg`; a
 * folder: each in it by its own name),
 * else the file the server kept for it (its "(file: …)" line after it), else one written to the cache here.
 */
export function pictureFiles(content: Part[], out: string | undefined): (Part | { type: "image"; mimeType: string; file: string; bytes: number })[] {
  const parts: (Part | { type: "image"; mimeType: string; file: string; bytes: number })[] = [];
  let pictures = 0;
  for (let at = 0; at < content.length; at++) {
    const part = content[at]!;
    if (part.type !== "image" || part.data === undefined) {
      parts.push(part);
      continue;
    }
    const bytes = Buffer.from(part.data, "base64");
    const kept = /^\(file: (.+)\)$/u.exec(content[at + 1]?.type === "text" ? (content[at + 1]!.text ?? "") : "")?.[1];
    if (kept !== undefined) at += 1;
    pictures += 1;
    const extension = part.mimeType === "image/png" ? "png" : part.mimeType === "image/webp" ? "webp" : "jpg";
    let file: string;
    const named = `${createHash("sha256").update(bytes).digest("hex").slice(0, 16)}.${extension}`;
    if (out !== undefined) {
      // A folder (one there, or a path ending in /): each picture in it by its own name.
      const folder = out.endsWith("/") || (fs.existsSync(out) && fs.statSync(out).isDirectory());
      file = resolve(folder ? join(out, named) : pictures === 1 ? out : out.replace(/(\.[^./]+)?$/u, (dot) => `-${pictures}${dot}`));
      const dir = parent(file);
      if (dir !== null && dir !== "") fs.mkdirSync(dir, { recursive: true });
      fs.writeFileSync(file, bytes);
    } else if (kept !== undefined && fs.existsSync(kept)) {
      file = kept;
    } else {
      const dir = join(target.home, "cache", "tool-pictures", "cli");
      fs.mkdirSync(dir, { recursive: true });
      file = join(dir, named);
      fs.writeFileSync(file, bytes);
    }
    parts.push({ type: "image", mimeType: part.mimeType ?? `image/${extension}`, file, bytes: bytes.length });
  }
  return parts;
}
