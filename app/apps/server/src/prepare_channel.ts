import type { App } from "./app.ts";
import * as channels from "./channels.ts";
import { ConvexFailure, query } from "./cloud.ts";
import { ApiError, bad } from "./http/errors.ts";

export const READY = { state: "ready" } as const;
export const MOVED = { state: "ready", moved: true } as const;
export const CHOOSE = { state: "choose-channel" } as const;

export async function linkedChannel(path: "edit:getProject" | "writer:getScript", args: Record<string, string>): Promise<string | undefined> {
  try {
    const row = await query(path, args) as { summary?: { channel?: string } } | null;
    return row?.summary?.channel;
  } catch (error) {
    if (error instanceof ConvexFailure && (error.status === 403 || error.status === 404)) return undefined;
    throw error;
  }
}

/** An explicit choice or an existing link can name the destination. A video's kind alone cannot. */
export async function destination(app: App, choice: unknown, linked: string | null | undefined): Promise<channels.Channel | null> {
  if (choice === undefined) {
    if (!linked) return null;
    const found = await channels.get(linked);
    if (found === null || found.archived || !(await channels.tokenCarries([found.key], app.store.home))) return null;
    return found;
  }
  if (typeof choice !== "string" || choice === "") throw bad("Choose a channel for this project.");
  const found = await channels.activeChannel(choice);
  if (!(await channels.tokenCarries([found.key], app.store.home))) throw new ApiError(403, "Ask an admin to give you this channel, or choose another.");
  return found;
}
