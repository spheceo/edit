import { readFileSync } from "node:fs";

import { bodyKey } from "../../apps/relay/src/db/bodies";
import type { D1, D1Statement } from "../../apps/relay/src/db/d1";
import { decode } from "../../apps/relay/src/db/ids";
import { columnsOf, insertOf, lineDifferences, lineOf, rowOf, SCHEMA, tableOf, type Sql } from "../../apps/relay/src/db/rows";
import { allRows, pool, type Target } from "./load";
import { sha256, type Snapshot } from "./snapshot";

/**
 * The switch's delta copy (D1_REWRITE.md, "The switch" 4): after the fence, a
 * second Convex snapshot brought onto a target the pre-copy filled, by what
 * differs and nothing else. Each table's rows are compared with the
 * snapshot's lines as load.ts's diff compares them (lineOf, number types
 * included): a document D1 lacks is inserted, one that differs has every
 * field set again (D1's own columns, a stored file's key and attachment, kept),
 * one Convex no longer has is deleted. A new stored file's bytes go to R2
 * first, checked against the snapshot's SHA-256 and size, as the loader does;
 * a file Convex deleted keeps its bytes on R2 (the way back may need them).
 * Table numbers the target lacks are added. Every write goes through the
 * tables' triggers, so the change log has the delta too.
 *
 * Writes nothing unless every changed document would come back the same.
 * Then load.ts's `diff` must be empty, which the switch checks.
 */

export type Delta = { inserted: number; updated: number; deleted: number; files: number; numbers: number; byTable: Record<string, string>; fileIds: string[] };

const BATCH = 100;

async function batched(db: D1, statements: D1Statement[]): Promise<void> {
  for (let at = 0; at < statements.length; at += BATCH) await db.batch(statements.slice(at, at + BATCH));
}

/** `UPDATE` of every field of `name`'s row (not D1's own columns), from the snapshot's line. */
function updateOf(name: string, row: Record<string, Sql>): { sql: string; values: Sql[] } {
  const table = tableOf(name);
  const columns = columnsOf(table).filter((column) => column.name !== "_id" && !table.extra.includes(column));
  return {
    sql: `UPDATE "${name}" SET ${columns.map((column) => `"${column.name}" = ?`).join(", ")} WHERE "_id" = ?`,
    values: [...columns.map((column) => row[column.name] ?? null), row._id ?? null],
  };
}

const homeOf = (target: Target, name: string): D1 => (SCHEMA.tables[name]?.home === "machines" ? target.machines : target.db);

export async function deltaCopy(snapshot: Snapshot, target: Target): Promise<Delta> {
  const delta: Delta = { inserted: 0, updated: 0, deleted: 0, files: 0, numbers: 0, byTable: {}, fileIds: [] };
  type Plan = { db: D1; statements: D1Statement[] };
  const plans: Plan[] = [];
  const unfit: string[] = [];

  const planTable = async (name: string, lines: string[], keep: (row: Record<string, Sql>) => Record<string, Sql> = (row) => row) => {
    const db = homeOf(target, name);
    const ours = new Map((await allRows(db, name)).map((row) => [String(row._id), row]));
    const statements: D1Statement[] = [];
    let inserted = 0;
    let updated = 0;
    for (const line of lines) {
      const id = (JSON.parse(line) as { _id: string })._id;
      const row = ours.get(id);
      ours.delete(id);
      if (row !== undefined && lineDifferences(line, lineOf(name, row)).length === 0) continue;
      const made = rowOf(name, line);
      for (const problem of made.problems) unfit.push(`${name} ${id} ${problem}`);
      if (row === undefined) {
        const { sql, values } = insertOf(name, keep(made.row));
        statements.push(db.prepare(sql).bind(...values));
        inserted++;
      } else {
        const { sql, values } = updateOf(name, made.row);
        statements.push(db.prepare(sql).bind(...values));
        updated++;
      }
    }
    for (const id of ours.keys()) statements.push(db.prepare(`DELETE FROM "${name}" WHERE "_id" = ?`).bind(id));
    delta.inserted += inserted;
    delta.updated += updated;
    delta.deleted += ours.size;
    if (inserted + updated + ours.size > 0) delta.byTable[name] = `+${inserted} ~${updated} -${ours.size}`;
    return statements.length > 0 ? { db, statements } : null;
  };

  // Each table read four at a time (a deployed D1 answers a page in ~0.5 s), planned in the snapshot's order.
  for (const plan of await pool([...snapshot.tables], 4, ([name, lines]) => planTable(name, lines))) if (plan !== null) plans.push(plan);

  // Stored files: a new one's bytes first, checked; its row with its key, as the loader writes it.
  const known = new Set(((await target.db.prepare('SELECT "_id" FROM "_storage"').all<{ _id: string }>()).results ?? []).map((row) => row._id));
  const fresh = snapshot.files.filter((file) => !known.has(file.id));
  for (const file of fresh) {
    const bytes = readFileSync(file.blob);
    const doc = JSON.parse(file.line) as { sha256: string; size: number; contentType?: string };
    const hash = await sha256(bytes);
    if (hash !== doc.sha256 || bytes.length !== doc.size) throw new Error(`Stored file ${file.id}: its bytes aren't what the snapshot says (sha256 or size); nothing copied.`);
  }
  const stored = await planTable("_storage", snapshot.files.map((file) => file.line), (row) => ({ ...row, key: bodyKey(String(row._id)) }));
  if (stored !== null) plans.push(stored);

  // Table numbers the target lacks (a table Convex made since the pre-copy).
  const numbers = new Set(((await target.db.prepare('SELECT "name" FROM "_tables"').all<{ name: string }>()).results ?? []).map((row) => row.name));
  const newNumbers = snapshot.numbers.filter((line) => !numbers.has((JSON.parse(line) as { name: string }).name));
  if (!numbers.has("_storage") && snapshot.files.length > 0) {
    const table = decode(snapshot.files[0].id)?.table;
    if (table !== undefined) plans.push({ db: target.db, statements: [target.db.prepare('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL)').bind("_storage", table)] });
  }
  if (newNumbers.length > 0) {
    plans.push({ db: target.db, statements: newNumbers.map((line) => { const doc = JSON.parse(line) as { name: string; id: number }; return target.db.prepare('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, ?)').bind(doc.name, doc.id, line); }) });
    delta.numbers = newNumbers.length;
  }

  if (unfit.length > 0) throw new Error(`${unfit.length} values wouldn't come back the same; nothing copied:\n  ${unfit.slice(0, 40).join("\n  ")}`);

  for (const file of fresh) {
    const bytes = readFileSync(file.blob);
    const doc = JSON.parse(file.line) as { sha256: string; contentType?: string };
    await target.r2.put(bodyKey(file.id), bytes, { sha256: Buffer.from(doc.sha256, "base64").toString("hex"), ...(doc.contentType === undefined ? {} : { httpMetadata: { contentType: doc.contentType } }) });
  }
  delta.files = fresh.length;
  delta.fileIds = fresh.map((file) => file.id);
  for (const plan of plans) await batched(plan.db, plan.statements);
  return delta;
}
