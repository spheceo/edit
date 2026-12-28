// Keep reasoning, tools and messages in wire order, including stable ids during streaming.
// A saved transcript can contain a tool that never received its closing event.
import type { ChatPart, TeamTool } from "@edit/types/chat";
import type { AgentEntry } from "./agent";

export function toolStatus(state: TeamTool["state"], live: boolean): AgentEntry["status"] {
  if (state === "running") return live ? "running" : "stopped";
  return state === "error" ? "failed" : "done";
}

export function traceEntries<Call>(
  parts: ChatPart<Call>[],
  prefix: string,
  at: number,
  tool: (call: Call, part: number, index: number) => AgentEntry,
  updated?: number,
): AgentEntry[] {
  return parts.flatMap((part, index): AgentEntry[] => {
    if (part.kind === "tools") return part.calls.map((call, i) => tool(call, index, i));
    if (part.kind === "thinking") return [{ id: `${prefix}-think-${index}`, kind: "thinking", text: part.text, status: part.active ? "running" : "done", at }];
    return [{ id: `${prefix}-text-${index}`, kind: "assistant", text: part.text, at, updated }];
  });
}
