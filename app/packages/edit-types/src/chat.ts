// Ideas and Thumbnails keep the same team conversation. Scripts stream the same
// ordered parts, with richer tool calls and their own saved transcript.
export type TeamTool = { id?: string; name: string; state: "running" | "done" | "error"; detail?: string };

/** One step of a live turn, in the order it happened. `thinking` with `active` is the block being written. */
export type ChatPart<Call = TeamTool> =
  | { kind: "thinking"; text: string; active: boolean }
  | { kind: "text"; text: string }
  | { kind: "tools"; calls: Call[] };

export type TeamTurn<Image = unknown> = {
  role: "you" | "claude";
  text: string;
  at: number;
  by?: string;
  workedMs?: number;
  tools?: TeamTool[];
  failed?: boolean;
  /** The pictures the person gave with the message. */
  images?: Image[];
  /** What they had changed by hand before sending it, as Claude is told (the server's thumbnails/by_hand.rs). */
  byHand?: string;
};

export type TeamRun = {
  state: "queued" | "running" | "done" | "failed" | "stopped";
  holder: string;
  by: string;
  startedAt: number;
  /** Its Mac's lease: renewed every minute while it runs; lapsed, another Mac may take the run (run_lease.rs). */
  renewedAt?: number;
  endedAt?: number;
  step?: string;
  error?: string;
  said?: string;
  tools?: TeamTool[];
  /** Words, reasoning and tools in order, while the turn is running on this Mac. */
  trace?: ChatPart[];
};
