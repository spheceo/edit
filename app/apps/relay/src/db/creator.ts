import { v } from "./port-kit";

/**
 * Who started a cloud project, script, idea or thumbnail, as Convex's
 * `convex/creator.ts` (accounts repo) keeps and shows them, for the D1 ports:
 * the signed-in person behind its first commit, as the relay read them from a
 * verified token. Kept on the row; lists show the name and picture, never the
 * email.
 */

export type Creator = { sub: string; name: string; email?: string; picture?: string };

/** Convex's `creatorFields` validator. */
export const CREATOR = v.object({ sub: v.string, name: v.string, email: v.optional(v.string), picture: v.optional(v.string) });

/** A creator as stored: each part within reason, absent parts left out. */
export const keptCreator = (actor: Creator): Creator => ({
  sub: actor.sub.slice(0, 200),
  name: actor.name.slice(0, 200),
  ...(actor.email ? { email: actor.email.slice(0, 254) } : {}),
  ...(actor.picture ? { picture: actor.picture.slice(0, 2000) } : {}),
});

/** A creator as every client's list may see it: no email. */
export const shownCreator = (creator: Creator | undefined) => (creator ? { sub: creator.sub, name: creator.name, picture: creator.picture ?? null } : null);
