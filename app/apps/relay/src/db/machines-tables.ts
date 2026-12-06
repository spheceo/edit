import { integer, real, sqliteTable, text } from "drizzle-orm/sqlite-core";

/**
 * The Machines object's own tables beside Convex's (D1_REWRITE.md, "A machine kick"), never sent to Convex.
 *
 * - `_kicks`: a kick or an unkick of a machine whose denial record in D1 (`accountKicked`, which the accounts Worker
 *   and the relay read) isn't known to be in step with the object yet. Written in the object's SQLite before D1 is
 *   asked, deleted once D1 has it and the object's own effects are in; the alarm finishes one that a crash or a failed
 *   D1 call left (db/machines/store.ts `reconcile`).
 */
export const kicks = sqliteTable("_kicks", {
  machineId: text("machineId").primaryKey(),
  /** "kick" or "unkick". */
  action: text("action").notNull(),
  /** Who asked (a person id). */
  by: text("by").notNull(),
  at: real("at").notNull(),
  tries: integer("tries").notNull(),
  lastError: text("lastError"),
});
