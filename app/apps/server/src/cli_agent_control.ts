// Steering and queueing a project agent from the shell (#143). The web chat
// already keeps a message sent mid-turn in the chat's queue and can steer one
// into the running conversation; these commands expose the same two actions
// without opening Edit.

import { api, checkFlags, flags, resolveProject, wantHelp, type ParsedFlags } from "./cli_client.ts";

interface QueuedMessage {
  id: string;
  text: string;
  at: number;
}

interface AgentChat {
  running?: boolean;
  queue?: QueuedMessage[];
}

const STEER_USAGE = 'usage: edit steer <project> "<message>" [--json]';
const QUEUE_USAGE = "usage: edit queue <project> [--drop <n|all>] [--json]";

const oneLine = (text: string) => text.replace(/\s+/gu, " ").trim();
const clip = (text: string, most = 100) => (text.length <= most ? text : `${text.slice(0, most - 1).trimEnd()}…`);

/** The queue as one line a message, numbered as --drop takes them. */
export function queueLines(queue: readonly QueuedMessage[]): string {
  if (queue.length === 0) return "No messages queued";
  return queue.map((item, index) => `${index + 1}. ${clip(oneLine(item.text))}  (${item.id})`).join("\n");
}

async function chatOf(project: string): Promise<AgentChat> {
  return api<AgentChat>("GET", `/api/projects/${encodeURIComponent(project)}/agent`);
}

/** `edit pause <project>` / `edit resume <project>` (#134). */
export async function pauseOrResume(command: "pause" | "resume", words: string[], given: ParsedFlags): Promise<void> {
  if (wantHelp(given)) {
    console.log(`usage: edit ${command} <project>`);
    return;
  }
  const query = words[0];
  if (query === undefined) throw new Error(`usage: edit ${command} <project>`);
  const found = await resolveProject(query);
  const done = await api<{ ok: boolean; paused: boolean }>("POST", `/api/projects/${encodeURIComponent(found.id)}/agent/${command}`, {});
  console.log(given.json ? JSON.stringify(done, null, 2) : command === "pause" ? `Paused ${found.id}: queued work waits; resume carries on in the same conversation` : `Resumed ${found.id}`);
}

/** `edit steer <project> "…"`: queue the words, then steer that queued message into the running turn. */
async function steer(given: ParsedFlags): Promise<void> {
  if (wantHelp(given)) {
    console.log(STEER_USAGE);
    return;
  }
  checkFlags(given, [], STEER_USAGE);
  const [query, ...words] = given.rest;
  const text = words.join(" ").trim();
  if (query === undefined || text === "") throw new Error(STEER_USAGE);
  const found = await resolveProject(query);
  const sendId = `steer-${crypto.randomUUID()}`;
  const sent = await api<{ ok: true; queued?: QueuedMessage }>("POST", `/api/projects/${encodeURIComponent(found.id)}/agent`, { text, send_id: sendId });
  if (sent.queued === undefined) {
    const out = { project: found.id, steered: false, sent: true };
    console.log(given.json ? JSON.stringify(out, null, 2) : `${found.name} (${found.shortId}): no turn was running, so it was sent as a new turn`);
    return;
  }
  await api("POST", `/api/projects/${encodeURIComponent(found.id)}/agent/queue/${encodeURIComponent(sent.queued.id)}/steer`, {});
  const out = { project: found.id, steered: true, queued: sent.queued.id };
  console.log(given.json ? JSON.stringify(out, null, 2) : `${found.name} (${found.shortId}): steering; the running turn stops after its current tool call and your message goes next`);
}

/** `edit queue <project>` lists the chat's queued messages; `--drop n|all` takes them out. */
async function queue(given: ParsedFlags): Promise<void> {
  if (wantHelp(given)) {
    console.log(QUEUE_USAGE);
    return;
  }
  checkFlags(given, ["drop"], QUEUE_USAGE);
  const [query] = given.rest;
  if (query === undefined || given.rest.length !== 1) throw new Error(QUEUE_USAGE);
  const found = await resolveProject(query);
  const before = await chatOf(found.id);
  const queued = before.queue ?? [];
  const drop = given.get("drop");
  if (drop === undefined) {
    const value = { project: found.id, running: before.running === true, queue: queued };
    console.log(given.json ? JSON.stringify(value, null, 2) : queueLines(queued));
    return;
  }
  let dropping: QueuedMessage[];
  if (drop === "all") dropping = queued;
  else {
    const at = Number(drop);
    if (!Number.isInteger(at) || at < 1 || at > queued.length) throw new Error(`--drop is a queue number 1–${Math.max(queued.length, 1)} or all`);
    dropping = [queued[at - 1]!];
  }
  let dropped = 0;
  for (const item of dropping) {
    const done = await api<{ cancelled?: boolean }>("POST", `/api/projects/${encodeURIComponent(found.id)}/agent/queue/${encodeURIComponent(item.id)}/cancel`, {});
    if (done.cancelled === true) dropped += 1;
  }
  const after = await chatOf(found.id);
  const value = { project: found.id, dropped, queue: after.queue ?? [] };
  const noun = dropped === 1 ? "message" : "messages";
  console.log(given.json ? JSON.stringify(value, null, 2) : `Dropped ${dropped} queued ${noun}; ${(after.queue ?? []).length} left`);
}

export async function run(args: string[]): Promise<void> {
  const given = flags(args.slice(1));
  if (args[0] === "steer") return steer(given);
  if (args[0] === "queue") return queue(given);
  if (args[0] === "pause" || args[0] === "resume") return pauseOrResume(args[0], given.rest, given);
  throw new Error("usage: edit steer|queue|pause|resume …");
}
