// The team's "changed: <topic>" feed (Sphe, Dec 6): when a write on D1 changes a topic, the relay tells every Edit
// server connected to the `Machines` object (../machines.ts, the socket each one already keeps open for the farm and
// remote support), and each refreshes that topic at once instead of waiting for its next poll. Polling stays, slowed to
// a reconciliation read per topic (the server's team_feed.ts), so a notice lost on the way still heals.
//
// - Who emits: the ports' one door, `answerOf` (ports.ts). A mutation's D1 runs through `recording`, which notes
//   each table a statement actually changed (`meta.changes` > 0) once the statement or its batch has committed, and
//   names that table's topic in `ctx.notices` ("changed:<topic>"). Nothing to keep up by hand as ports are added: a
//   port that writes a table carries its topic, whatever path its writes take (tx.ts, docs.ts, a bare batch).
// - Who tells: the route that ran the port, after it answered (changes.ts `tellChanged`): the reviews it changed to their live
//   pages (feedback.ts `tellReviews`, as before) and every topic in ONE call to `Machines` (`/changed`), however many
//   rows or tables the write touched. Nothing named, no call.
// - What it says: only a topic's name, never a row. Each server then reads that topic as itself, so the relay's authz
//   decides what it sees, as on any poll. A topic whose rows are one person's (`SCOPED`) is named with whose
//   ("seen@<sub>") and reaches only that person's sockets.
// - Older builds: an Edit server before this ignores the frame (machines_line.ts drops a `t` it doesn't know); one
//   since hears `{t: "hello", feed: true}` as it connects and polls at the old rate until it has, so against a relay
//   without the feed, or one still on Convex (whose writes never pass here), nothing changes.
//
// Topics are coarse on purpose (a domain, not a row): a notice costs each server one read of that topic, which is
// what its poll cost anyway. A table no server follows has no topic and costs nothing.

import type { D1, D1Result, D1Statement } from "./d1";
import { SCRIPTS_TABLE } from "../script_names";

/** Each followed table's topic: what an Edit server (team_feed.ts) or its page reads on a timer. */
export const TOPICS: Record<string, string> = {
  // Home's list (who's editing what, and each edit's latest), the edit's own check of a project held elsewhere.
  editProjects: "projects",
  projectSizes: "projects",
  editLocks: "projects",
  editLater: "later",
  editSeen: "seen",
  editNotes: "notes",
  reviews: "reviews",
  reviewNotes: "reviews",
  reviewVersions: "reviews",
  ideas: "ideas",
  thumbnails: "thumbnails",
  thumbnailAssets: "thumbnails",
  [SCRIPTS_TABLE]: "scripts",
};

/**
 * Writes that change nothing a follower lists, so they tell no one: a lease renewed (every 30 s for each edit and
 * script open anywhere) moves only its `until`, where its take and release (who's editing) are told.
 */
const QUIET = [/^\s*UPDATE "editLocks" SET "until" = \? WHERE/];

/** Topics whose rows are each one person's (`editSeen.sub`): told only to that person's sockets. */
export const SCOPED = new Set(["seen"]);

/** The table a write statement changes, or null for a read (and anything this doesn't recognise as a write). */
export function writtenTable(sql: string): string | null {
  const found = /^\s*(?:INSERT(?:\s+OR\s+\w+)?\s+INTO|REPLACE\s+INTO|UPDATE(?:\s+OR\s+\w+)?|DELETE\s+FROM)\s+["`[]?(\w+)/i.exec(sql);
  return found?.[1] ?? null;
}

class Recorded implements D1Statement {
  constructor(
    readonly inner: D1Statement,
    readonly table: string | null,
    private readonly noted: (table: string) => void,
  ) {}

  bind(...values: unknown[]): D1Statement {
    return new Recorded(this.inner.bind(...values), this.table, this.noted);
  }

  /** After the statement committed: its table, when it changed a row (`meta.changes` counts none for a no-op). */
  note(result: D1Result<unknown> | null): void {
    if (this.table !== null && (result === null || result.meta.changes > 0)) this.noted(this.table);
  }

  async first<T = Record<string, unknown>>(column?: string): Promise<T | null> {
    const value = column === undefined ? await this.inner.first<T>() : await this.inner.first<T>(column);
    this.note(null);
    return value;
  }

  async all<T = Record<string, unknown>>(): Promise<D1Result<T>> {
    const result = await this.inner.all<T>();
    this.note(result);
    return result;
  }

  async run<T = Record<string, unknown>>(): Promise<D1Result<T>> {
    const result = await this.inner.run<T>();
    this.note(result);
    return result;
  }

  async raw<T = unknown[]>(): Promise<T[]> {
    const rows = await this.inner.raw<T>();
    this.note(null);
    return rows;
  }
}

/**
 * `db` noting the tables its writes changed into `written`, once each has committed (a batch that fails, a guard's
 * rollback included, notes nothing). `base` is the database itself, for what's kept per database (port-kit.ts
 * `tableNumber`).
 */
export function recording(db: D1, written: Set<string>): D1 & { base: D1 } {
  const noted = (table: string) => written.add(table);
  return {
    base: (db as { base?: D1 }).base ?? db,
    prepare: (sql) => new Recorded(db.prepare(sql), QUIET.some((quiet) => quiet.test(sql)) ? null : writtenTable(sql), noted),
    async batch<T = Record<string, unknown>>(statements: D1Statement[]): Promise<D1Result<T>[]> {
      const results = await db.batch<T>(statements.map((one) => (one instanceof Recorded ? one.inner : one)));
      statements.forEach((one, i) => {
        if (one instanceof Recorded) one.note((results[i] as D1Result<unknown> | undefined) ?? null);
      });
      return results;
    },
    exec: (sql) => db.exec(sql),
  };
}

/** The notices ("changed:<topic>", "changed:<topic>@<sub>") for the tables a write changed, as `who` (the caller's sub). */
export function noticesOf(written: Iterable<string>, who: string | undefined): string[] {
  const topics = new Set<string>();
  for (const table of written) {
    const topic = TOPICS[table];
    if (topic === undefined) continue;
    if (!SCOPED.has(topic)) topics.add(`changed:${topic}`);
    else if (who !== undefined) topics.add(`changed:${topic}@${who}`);
  }
  return [...topics];
}
