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
