import { seeded } from "./runner";

/**
 * Who and what the library, channel and group scenarios (library.ts, channels.ts, groups.ts) are played with: the
 * same people and rows in each, so a scenario reads as the team's own day. Not a scenario itself (run.ts skips `_`).
 */

export const START = 1_800_000_000_000;
export const DAY = 86_400_000;
export const EDIT = { sub: "", name: "Edit" };

/** accountPeople rows: their perms as accounts keeps them (`<app>:<feature>`). */
export const personRow = (email: string, perms: string[]) => ({
  email,
  emailKey: email,
  name: email.split("@")[0]!,
  image: null,
  googleSub: null,
  perms,
  epoch: 0,
  addedAt: START - 30 * DAY,
  addedBy: null,
  lastSignInAt: START - DAY,
  apps: { edit: START - DAY },
});

/** The relay's own calls in D1 (no person): `sub` "", nothing held. */
export const NOBODY = { sub: "", admin: false, perms: [] as string[] };
export const ADMIN = { sub: "person-admin", admin: true, perms: ["use"] };

export const actorOf = (caller: { sub: string }, name: string) => ({ sub: caller.sub, name, email: `${name.toLowerCase()}@example.com`, picture: `https://pictures.example/${name}` });

/** A channel row as Convex keeps it. */
export const channelRow = (key: string, title: string, extra: Record<string, unknown> = {}) => ({
  key,
  title,
  description: `${title}'s channel`,
  fetchedAt: START - 10 * DAY,
  addedBy: EDIT,
  at: START - 10 * DAY,
  by: EDIT,
  ...extra,
});

export const youtubeOf = (id: string, title: string, extra: Record<string, unknown> = {}) => ({ youtubeId: id, title, description: `${title}, on YouTube`, ...extra });

/** A YouTube channel id: UC and 22 more. */
export const ucOf = (letter: string) => `UC${letter.repeat(22)}`;

export const itemRow = (key: string, extra: Record<string, unknown> = {}) => {
  const kind = key.slice(0, key.indexOf(":"));
  const name = key.slice(key.lastIndexOf("/") + 1).replace(/^[a-z]+:/, "");
  return { key, kind, name, current: 1, latest: 1, at: START - 5 * DAY, by: EDIT, ...extra };
};

export const versionRow = (key: string, n: number, extra: Record<string, unknown> = {}) => ({ key, n, at: START - 5 * DAY + n, by: EDIT, ...extra });

export const FILES = [{ path: "index.tsx", sha256: "a".repeat(64), size: 1200 }];

export const projectRow = (projectId: string, summary: Record<string, unknown>, body: number) => ({
  projectId,
  name: projectId,
  rev: 3,
  body: seeded("_storage", body),
  bodySize: 100,
  updatedAt: START - DAY,
  updatedBy: "someone",
  summary,
});

export { seeded };
