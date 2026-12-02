// First-open preparation for an edit saved before projects belonged to channels.
// Store.relabel sets the channel, format marker and removal hold in one revision.
// The timeline and existing graphics are read by the same renderer after preparation.
// A held lock or active job blocks preparation. The chat stays readable and its next turn starts a new session.

import type { App } from "./app.ts";
import * as busy from "./busy.ts";
import * as cloud from "./cloud.ts";
import * as diag from "./diag.ts";
import { ApiError } from "./http/errors.ts";
import type { Project } from "./model.ts";
import { CHOOSE, destination, linkedChannel, MOVED, READY } from "./prepare_channel.ts";
import { agentPanel } from "./seams.ts";
import { refusalOf } from "./store.ts";
import * as writer from "./writer/store.ts";

const hasChannel = (project: Project): boolean => typeof project.channel === "string" && project.channel !== "";

/** Prepare the edit after the normal cloud open, before loading the editor. */
export async function prepareEdit(app: App, project: Project, choice: unknown) {
  if (hasChannel(project) || project.origin === "dev" || !cloud.enabled()) return READY;
  const script = project.script?.source?.startsWith("writer:") ? project.script.source.slice("writer:".length) : null;
  let linked = project.channel;
  if (!linked && choice === undefined && script !== null && writer.idOk(script)) {
    const dir = writer.scriptDir(writer.dataDir(app.store.home), script);
    try {
      linked = writer.read(dir).channel;
    } catch {
      // It may only be in the cloud.
    }
    if (!linked) linked = await linkedChannel("writer:getScript", { scriptId: script });
  }
  const channel = await destination(app, choice, linked);
  if (channel === null) return CHOOSE;
  await convert(app, project.id, channel);
  return MOVED;
}

/** The person's change, as changes.ts reads an origin ("ui-…": the person), from no page (every open one takes it). */
export const ORIGIN = "ui-home";

/** Prepare an unassigned project `id` for `channel`; refused in words that say what to do. */
export async function convert(app: App, id: string, channel: { key: string; title: string }): Promise<{ id: string; channel: string; rev: number }> {
  const before = app.store.get(id);
  if (before === null) throw new ApiError(404, "This edit isn't on this computer: open it here once, then move it.");
  if (hasChannel(before.project)) {
    if (before.project.channel === channel.key) return { id, channel: channel.key, rev: before.rev };
    throw new ApiError(409, "This project already has a channel. Open it again.");
  }
  // Theirs after the move as before it: the channel's (tokenCarries, asked by the route) and its kind of video.
  const refused = refusalOf(before.project, { ...before.project, channel: channel.key } as typeof before.project);
  if (refused !== null) throw new ApiError(403, refused);
  // The cloud's lock first (taking a newer version from the cloud as it does), so what's checked below is what's moved.
  try {
    await app.store.mayWrite(id);
  } catch (error) {
    throw new ApiError(409, diag.messageOf(error));
  }
  const running = busy.workFor(app, id);
  if (running.length > 0) throw new ApiError(409, `${capital(listed(running))} ${running.length === 1 ? "is" : "are"} under way on this edit: move it once ${running.length === 1 ? "it's" : "they're"} done.`);
  // Held from any removal of the channel's in the same save that makes it the channel's (`removal_held`: kept in the
  // project as a fact about it; nothing reads it since removal went, Dec 2).
  let moved;
  try {
    moved = await app.store.relabel(id, ORIGIN, { channel: channel.key, removal_held: true });
  } catch (error) {
    throw new ApiError(409, diag.messageOf(error));
  }
  const { live, changed } = moved;
  if (changed) {
    try {
      agentPanel(app).newConversation?.(id);
    } catch (error) {
      diag.warn("channels", `${id}: a new conversation after the move: ${diag.messageOf(error)}`);
    }
    diag.info("channels", `${live.project.name} moved onto ${channel.title} at rev ${live.rev}`);
  }
  return { id, channel: channel.key, rev: live.rev };
}

const capital = (text: string) => text.charAt(0).toUpperCase() + text.slice(1);

function listed(items: string[]): string {
  return items.length <= 1 ? (items[0] ?? "") : `${items.slice(0, -1).join(", ")} and ${items.at(-1)}`;
}
