import { ArgsError, only } from "./port-kit";
import { v, type Decoded } from "./validate";

/**
 * Who started a cloud project, script, idea or thumbnail, as accounts'
 * `convex/creator.ts` says it, for the D1 ports: the signed-in person behind
 * its first commit, as the relay read them from a verified token (cloud.ts
 * `actorOf`). Kept on the row; the lists show the name and picture, never the
 * email.
 */

export const creatorFields = v.object({ sub: v.string(), name: v.string(), email: v.optional(v.string()), picture: v.optional(v.string()) });
export type Creator = Decoded<typeof creatorFields>;

/** `v.optional(creatorFields)`: the argument as Convex's validator takes it (absent: none). */
export function creatorArg(args: Record<string, unknown>, name: string): Creator | undefined {
  const given = args[name];
  if (given === undefined) return undefined;
  const fields = given as Record<string, unknown>;
  const bad = () => new ArgsError(`Value does not match validator. Path: .${name}`);
  if (typeof given !== "object" || given === null || Array.isArray(given)) throw bad();
  if (typeof fields.sub !== "string" || typeof fields.name !== "string") throw bad();
  if (fields.email !== undefined && typeof fields.email !== "string") throw bad();
  if (fields.picture !== undefined && typeof fields.picture !== "string") throw bad();
  only(fields, ["sub", "name", "email", "picture"]);
  return fields as Creator;
}

/** A creator as stored: each part within reason, absent (or empty) parts left out. */
export const keptCreator = (actor: Creator): Creator => ({
  sub: actor.sub.slice(0, 200),
  name: actor.name.slice(0, 200),
  ...(actor.email ? { email: actor.email.slice(0, 254) } : {}),
  ...(actor.picture ? { picture: actor.picture.slice(0, 2000) } : {}),
});

/** Changes made by the app itself are credited to Edit. */
export const byOf = (actor?: Creator) => keptCreator(actor ?? { sub: "", name: "Edit" });

/** A creator as every client's list may see it: no email. */
export const shownCreator = (creator: Creator | null | undefined) => (creator ? { sub: creator.sub, name: creator.name, picture: creator.picture ?? null } : null);
