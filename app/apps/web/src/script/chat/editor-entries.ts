// A script's conversation as the editor chat's entries, so the script,
// ideas, thumbnails and editor chats all render through the same turns
// and composer (ChatTurns + ChatComposer). Only the words differ: a
// script tool's label is its entry text, named by toolLabel.

import type { AgentEntry } from "../../lib/agent";
import { traceEntries, toolStatus } from "../../lib/chatTrace";
import type { BuildStatus, ChatTurn } from "../types";
import { toolLabel, turnParts } from "./turn";

type LiveTurn = { text: string; trace?: ChatTurn["trace"]; parts?: NonNullable<BuildStatus["turn"]>["parts"] };

function assistantEntries(prefix: string, turn: LiveTurn & { failed?: boolean; workedMs?: number }, at: number, live: boolean): AgentEntry[] {
  const updated = turn.workedMs !== undefined ? at + turn.workedMs : undefined;
  const parts = turn.parts ?? turnParts(turn.failed ? "" : turn.text, turn.trace);
  const entries = traceEntries(parts, prefix, at, (call) => {
    const title = call.label || toolLabel(call.tool ?? "", call.state !== "running");
    return {
      id: `${prefix}-tool-${call.id}`,
      kind: "tool",
      tool: call.tool,
      text: title,
      title,
      detail: call.detail,
      status: toolStatus(call.state, live),
      at,
      updated,
    };
  }, updated);
  if (turn.failed) entries.push({ id: `${prefix}-error`, kind: "error", text: turn.text, at });
  return entries;
}

/** The footage files a message carried, shown above its words as the editor's are (sound by its name, the rest as video). */
const attachments = (names: readonly string[]): Pick<AgentEntry, "attachments"> =>
  names.length === 0 ? {} : { attachments: names.map((name) => ({ name, kind: /\.(mp3|m4a|wav|aac|ogg|oga|opus|flac|wma|amr)$/iu.test(name) ? ("audio" as const) : ("video" as const), url: null })) };

/**
 * Saved turns, the turn being written (`live`, with what was just asked
 * as `sent`), in the editor chat's shape. Reset asks are left out: the
 * caller shows them in the composer's tray, as the editor does.
 */
export function scriptEntries(chat: ChatTurn[], live?: LiveTurn | null, sent?: string | null, since = Date.now(), sentFiles: readonly string[] = []): AgentEntry[] {
  const entries: AgentEntry[] = [];
  chat.forEach((turn, index) => {
    if (turn.reset) return;
    if (turn.role === "producer") {
      entries.push({ id: `saved-${index}-user`, kind: "user", text: turn.text, at: turn.at, ...attachments(turn.files ?? []) });
    } else {
      entries.push(...assistantEntries(`saved-${index}`, turn, turn.at, false));
    }
  });
  // Stamped when it was sent, not on every render, so its time and the thinking words keep counting.
  if (sent) entries.push({ id: "live-user", kind: "user", text: sent, at: since, ...attachments(sentFiles) });
  if (live) entries.push(...assistantEntries("live", live, since, true));
  return entries;
}
