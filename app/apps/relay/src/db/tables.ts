import { sql } from "drizzle-orm";
import { check, index, integer, real, sqliteTable, text } from "drizzle-orm/sqlite-core";

/**
 * D1's own tables beside Convex's (D1_REWRITE.md): written by hand, never sent
 * to Convex.
 *
 * - `_changes`: the change log for the way back. Every insert, update and
 *   delete of a Convex table appends its row as it now is (none for a delete),
 *   by trigger in the same transaction (migrations, scripts/d1/schema.ts
 *   `triggers`), the loader's copy included: replayed in `seq` order from
 *   empty, it is the database (scripts/d1/reverse.ts). The `Machines` object
 *   keeps its own.
 * - `_tables`: Convex's table numbers (a snapshot's `_tables`, and `_storage`'s
 *   from its ids), so new ids are Convex ids of the right table (ids.ts) and
 *   the way back imports each table under its number. `raw` is the snapshot's
 *   line as exported (none for `_storage`, which a snapshot doesn't list).
 * - `_uploads`: an upload URL handed out and not yet used (bodies.ts): the
 *   storage id it will get, a hash of its secret, who asked, until when.
 * - `_guard`: always empty. A transaction's commit (tx.ts) starts with one
 *   statement per read, inserting a row here only when what it read has
 *   changed since; the row breaks `stale_read`, which aborts the whole batch,
 *   and the transaction runs again on what's there now.
 */

export const changes = sqliteTable("_changes", {
  seq: integer("seq").primaryKey({ autoIncrement: true }),
  /** When, in ms (informational: `seq` is the order). */
  at: real("at").notNull(),
  tbl: text("tbl").notNull(),
  rowId: text("rowId").notNull(),
  op: text("op", { enum: ["insert", "update", "delete"] }).notNull(),
  /** The row after the write, as JSON (REALs with 17 significant digits); null for a delete. */
  row: text("row"),
}, (t) => [index("_changes_by_row").on(t.tbl, t.rowId, t.seq)]);

export const convexTableNumbers = sqliteTable("_tables", {
  name: text("name").primaryKey(),
  number: integer("number").notNull(),
  raw: text("raw"),
});

export const uploads = sqliteTable("_uploads", {
  /** The `_storage` id the upload is stored under. */
  storageId: text("storageId").primaryKey(),
  /** SHA-256 (hex) of the URL's secret; the secret itself is only ever in the URL. */
  secretHash: text("secretHash").notNull(),
  by: text("by").notNull(),
  createdAt: real("createdAt").notNull(),
  expiresAt: real("expiresAt").notNull(),
}, (t) => [index("_uploads_by_expiry").on(t.expiresAt)]);

export const guard = sqliteTable("_guard", {
  ok: integer("ok").notNull(),
}, (t) => [check("stale_read", sql`${t.ok} = 1`)]);

// One clock per team project. Separate from editSeen (Home badges), locks and
// body revisions so background traffic can never manufacture a visit.
export const activity = sqliteTable("_activity", {
  key: text("key").primaryKey(),
  openedAt: integer("openedAt").notNull().default(0),
  workedAt: integer("workedAt").notNull().default(0),
});
