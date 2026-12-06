/**
 * Who may reach what, as Convex's `convex/access.ts` (accounts repo) says it,
 * for the D1 ports (D1_REWRITE.md, "Access"): the same `caller` the relay
 * already verified (auth.ts `withCaller`: `{sub, admin, perms}`), checked the
 * same way. Each check moves here as the functions that use it are ported, word
 * for word, so a port refuses exactly what Convex refused.
 */

import { PortError, type PortCaller } from "./port-kit";

export type { PortCaller };

/** Refused: not this person's. `data.code` is "forbidden" (access.ts `forbidden`). */
export const forbidden = (message: string) => new PortError({ code: "forbidden", message });

export const has = (caller: PortCaller, id: string) => caller.admin || caller.perms.includes(id);
const any = (caller: PortCaller, prefix: string) => caller.admin || caller.perms.some((perm) => perm.startsWith(prefix));

/** Whether the caller holds any channel, in full or by its label (admins every one). */
export const holdsAnyChannel = (caller: PortCaller) => any(caller, "channel.");

/** Whether the caller edits video of any kind (what a project's upload needs): a channel's included. */
export const editsVideo = (caller: PortCaller) => any(caller, "edit.") || has(caller, "video.subtitles") || holdsAnyChannel(caller);

const isObject = (value: unknown): value is Record<string, unknown> => typeof value === "object" && value !== null && !Array.isArray(value);

/** The channel a summary names (Edit V2's work), or null: none, or "" (V1's). */
export function channelOf(summary: unknown): string | null {
  const channel = isObject(summary) ? summary.channel : undefined;
  return typeof channel === "string" && channel !== "" ? channel : null;
}

/** Whether the caller holds this channel, in full or by its label (admins every one). */
export const holdsChannel = (caller: PortCaller, channel: string) => caller.admin || caller.perms.includes(`channel.${channel}`) || caller.perms.includes(`channel.${channel}.label`);

export const PROJECT_UNAVAILABLE = "This project isn't available to your account: an admin can give you its kind of video at accounts.spheceo.com.";

/** What the kinds rule needs of a project. */
export type Shape = { style: string; subtitles: boolean; footageOnly: boolean; channel?: string };

const STYLES = new Set(["bodycam", "interrogation", "courtroom", "commentary", "horror", "shorts"]);

/** A project's shape from its summary (none: an edit in the default style). */
export function shapeOf(summary: unknown): Shape {
  const field = (name: string) => (isObject(summary) ? summary[name] : undefined);
  const style = field("style");
  return {
    style: typeof style === "string" && STYLES.has(style) ? style : "bodycam",
    subtitles: field("subtitles") === true,
    footageOnly: field("footageOnly") === true,
    ...(typeof field("channel") === "string" ? { channel: field("channel") as string } : {}),
  };
}

/** Whether the caller may see and change a project of this shape: a channel's by the channel alone. */
export function mayWork(caller: PortCaller, shape: Shape) {
  if (caller.admin) return true;
  const channel = channelOf(shape);
  if (channel !== null) return holdsChannel(caller, channel);
  if (!shape.subtitles && caller.perms.includes(`edit.${shape.style}`)) return true;
  return caller.perms.includes("video.subtitles") && (shape.subtitles || shape.footageOnly);
}

/** What `mayOpenProject` reads: a project's row by its id (tx.ts `Tx` reads rows this way). */
export interface ProjectReader {
  unique(table: string, range: { index: string; eq: Record<string, unknown> }): Promise<Record<string, unknown> | null>;
}

/** Whether the caller may work on this project: one not in the cloud is anyone's to start. */
export async function mayOpenProject(reader: ProjectReader, caller: PortCaller, projectId: string) {
  if (caller.admin) return true;
  const row = await reader.unique("editProjects", { index: "by_project", eq: { projectId } });
  return row === null || mayWork(caller, shapeOf(row.summary));
}

/** Refuses a project outside the caller's kinds (no caller: as before). */
export async function needProject(reader: ProjectReader, caller: PortCaller | undefined, projectId: string) {
  if (caller && !(await mayOpenProject(reader, caller, projectId))) throw forbidden(PROJECT_UNAVAILABLE);
}
