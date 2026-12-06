import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { BODIES, bodyKey } from "../../apps/relay/src/db/bodies";
import type { D1, D1Statement } from "../../apps/relay/src/db/d1";
import { decode } from "../../apps/relay/src/db/ids";
import { local, type R2Like } from "../../apps/relay/src/db/local";
import { insertOf, lineDifferences, lineOf, rowOf, SCHEMA, type Sql } from "../../apps/relay/src/db/rows";
import { checkIdentifiers } from "./ids";
import { remoteTarget, type RemoteEnvironment } from "./remote";
import { exportOf, readSnapshot, sha256, type Environment, type Snapshot } from "./snapshot";

/**
 * The loader and its diff (D1_REWRITE.md, "Proving the new backend: the
 * loader"): one consistent Convex snapshot into D1, the Machines object's
 * tables and R2, then compared field by field and hash by hash. The diff must
 * be empty. Then every identifier a client can hold is asked for again
 * through its port (ids.ts). An export made here is deleted at the end.
 *
 *   bun scripts/d1/load.ts --from dev --persist-to ~/.edit-mig-d1       # export dev (read only), load, diff
 *   bun scripts/d1/load.ts --snapshot <unzipped export> [--persist-to <dir>]
 *   bun scripts/d1/load.ts --from dev --to dev        # into dev's deployed D1 and R2 (remote.ts): the pre-copy
 *
 * Into a local D1 and R2 (Miniflare, as `wrangler --local`: see
 * apps/relay/src/db/local.ts); with no --persist-to, a fresh one under the
 * system's temp dir, gone at the end.
 *
 * What's kept as exported (accounts' mamagi-copy.ts lessons): every `_id` and
 * `_creationTime`; each table's number (`_tables`, and `_storage`'s from its
 * ids), so new ids are of the same table and the way back imports under the
 * same numbers; each field's text as written, so `6.0` stays a float64 and an
 * int64 stays one. Each stored file's bytes go to R2 under an opaque,
 * immutable key (`edit/projects/uploads/<storage id>`, bodies.ts), checked
 * against the snapshot's SHA-256 and size before its row is written. Every
 * row the loader writes is in the change log too (the triggers), so the log
 * alone rebuilds the database (reverse.ts).
 *
 * It loads only into empty tables: the switch's delta copy is a later step.
 */

export type Target = { db: D1; machines: D1; r2: R2Like };

/** Statements per batch, and about how many bytes of values (D1 takes a row up to 2 MB). */
const BATCH_ROWS = 200;
const BATCH_BYTES = 4_000_000;

async function batched(db: D1, statements: { statement: D1Statement; bytes: number }[]): Promise<void> {
  let group: D1Statement[] = [];
  let bytes = 0;
  for (const item of statements) {
    if (group.length > 0 && (group.length >= BATCH_ROWS || bytes + item.bytes > BATCH_BYTES)) {
      await db.batch(group);
      group = [];
      bytes = 0;
    }
    group.push(item.statement);
    bytes += item.bytes;
  }
  if (group.length > 0) await db.batch(group);
}

const sizeOf = (values: Sql[]) => values.reduce<number>((sum, value) => sum + (typeof value === "string" ? value.length : 8), 0);

export async function load(snapshot: Snapshot, target: Target): Promise<Record<string, number>> {
  const counts: Record<string, number> = {};
  // Only into empty tables.
  for (const [name, table] of Object.entries(SCHEMA.tables)) {
    const db = table.home === "machines" ? target.machines : target.db;
    const found = await db.prepare(`SELECT count(*) AS n FROM "${name}"`).first<{ n: number }>();
    if ((found?.n ?? 0) > 0) throw new Error(`${name} already has rows: the loader fills only an empty database.`);
  }

  // Every document checked first: nothing is written if one wouldn't come back the same.
  const unfit: string[] = [];
  const rows = new Map<string, Record<string, Sql>[]>();
  for (const [name, lines] of snapshot.tables) {
    rows.set(name, lines.map((line) => {
      const { row, problems } = rowOf(name, line);
      for (const problem of problems) unfit.push(`${name} ${String(row._id)} ${problem}`);
      return row;
    }));
  }
  const files = snapshot.files.map((file) => {
    const { row, problems } = rowOf("_storage", file.line);
    for (const problem of problems) unfit.push(`_storage ${file.id} ${problem}`);
    return { ...file, row: { ...row, key: bodyKey(file.id) } };
  });
  if (unfit.length > 0) throw new Error(`${unfit.length} values wouldn't come back the same; nothing loaded:\n  ${unfit.slice(0, 40).join("\n  ")}`);

  // Table numbers: the snapshot's, and `_storage`'s from its files' ids.
  const numbers: { statement: D1Statement; bytes: number }[] = snapshot.numbers.map((line) => {
    const doc = JSON.parse(line) as { name: string; id: number };
    return { statement: target.db.prepare('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, ?)').bind(doc.name, doc.id, line), bytes: line.length };
  });
  const storageTable = files.length > 0 ? decode(files[0].id)?.table : undefined;
  if (storageTable !== undefined) numbers.push({ statement: target.db.prepare('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL)').bind("_storage", storageTable), bytes: 16 });
  await batched(target.db, numbers);
  counts._tables = numbers.length;

  // Each file's bytes to R2, checked, before its row.
  for (const file of files) {
    const bytes = readFileSync(file.blob);
    const doc = JSON.parse(file.line) as { sha256: string; size: number; contentType?: string };
    const hash = await sha256(bytes);
    if (hash !== doc.sha256 || bytes.length !== doc.size) throw new Error(`Stored file ${file.id}: its bytes aren't what the snapshot says (sha256 or size).`);
    await target.r2.put(bodyKey(file.id), bytes, { sha256: Buffer.from(hash, "base64").toString("hex"), ...(doc.contentType === undefined ? {} : { httpMetadata: { contentType: doc.contentType } }) });
  }
  await batched(target.db, files.map((file) => {
    const { sql, values } = insertOf("_storage", file.row);
    return { statement: target.db.prepare(sql).bind(...values), bytes: sizeOf(values) };
  }));
  counts._storage = files.length;

  for (const [name, list] of rows) {
    const db = SCHEMA.tables[name].home === "machines" ? target.machines : target.db;
    await batched(db, list.map((row) => {
      const { sql, values } = insertOf(name, row);
      return { statement: db.prepare(sql).bind(...values), bytes: sizeOf(values) };
    }));
    counts[name] = list.length;
  }
  return counts;
}

/** `work` over `items`, `width` at a time, answers in their order (a deployed D1 or R2 answers each call in ~0.5 s). */
export async function pool<T, U>(items: readonly T[], width: number, work: (item: T) => Promise<U>): Promise<U[]> {
  const out: U[] = new Array(items.length);
  let next = 0;
  const lane = async () => {
    for (let at = next++; at < items.length; at = next++) out[at] = await work(items[at]);
  };
  await Promise.all(Array.from({ length: Math.min(width, items.length) }, lane));
  return out;
}

/** Every object's size under `prefix`, a listing page at a time (one call per 1000, never one per object). */
export async function sizesUnder(r2: R2Like, prefix: string): Promise<Map<string, number>> {
  const sizes = new Map<string, number>();
  for (let cursor: string | undefined; ; ) {
    const page = await r2.list({ prefix, ...(cursor === undefined ? {} : { cursor }) });
    for (const object of page.objects) sizes.set(object.key, object.size);
    if (!page.truncated || page.cursor === undefined) return sizes;
    cursor = page.cursor;
  }
}

/** Every row of a table, a page at a time by `_id` (a deployed D1's answer to one query is bounded). */
export async function allRows(db: D1, name: string): Promise<Record<string, unknown>[]> {
  const rows: Record<string, unknown>[] = [];
  for (let after = ""; ; ) {
    const page = (await db.prepare(`SELECT * FROM "${name}" WHERE "_id" > ? ORDER BY "_id" LIMIT 1000`).bind(after).all()).results ?? [];
    rows.push(...page);
    if (page.length < 1000) return rows;
    after = String(page[page.length - 1]._id);
  }
}

/**
 * Every difference between the snapshot and what's loaded: rows missing or
 * extra, each field (number types and exact values included), the table
 * numbers, and each stored file's bytes on R2 (SHA-256 and size against the
 * snapshot's, and against the snapshot's own bytes). Empty: the same.
 *
 * `hashed`: the stored files whose bytes are fetched and hashed (all, when not
 * given); the others are checked present at their size. The switch hashes only
 * what its delta copied: the pre-copy's diff hashed the rest.
 */
export async function diff(snapshot: Snapshot, target: Target, hashed?: Set<string>): Promise<string[]> {
  const compare = async (name: string, lines: string[], db: D1) => {
    const out: string[] = [];
    const ours = new Map((await allRows(db, name)).map((row) => [String(row._id), row]));
    for (const line of lines) {
      const id = (JSON.parse(line) as { _id: string })._id;
      const row = ours.get(id);
      if (row === undefined) {
        out.push(`${name} ${id}: not loaded`);
        continue;
      }
      ours.delete(id);
      for (const difference of lineDifferences(line, lineOf(name, row))) out.push(`${name} ${id} ${difference}`);
    }
    for (const id of ours.keys()) out.push(`${name} ${id}: loaded, not in the snapshot`);
    return out;
  };
  // The tables read four at a time (rehearsal 1: one after another, ~11 s of a deployed D1's answers).
  const tables: [string, string[], D1][] = [...snapshot.tables].map(([name, lines]) => [name, lines, SCHEMA.tables[name].home === "machines" ? target.machines : target.db]);
  tables.push(["_storage", snapshot.files.map((file) => file.line), target.db]);
  const out = (await pool(tables, 4, ([name, lines, db]) => compare(name, lines, db))).flat();

  const numbers = new Map(((await target.db.prepare('SELECT * FROM "_tables"').all<{ name: string; number: number; raw: string | null }>()).results ?? []).map((row) => [row.name, row]));
  for (const line of snapshot.numbers) {
    const doc = JSON.parse(line) as { name: string; id: number };
    const kept = numbers.get(doc.name);
    if (kept === undefined || kept.number !== doc.id || kept.raw !== line) out.push(`_tables ${doc.name}: ${kept === undefined ? "not loaded" : `${kept.number}, the snapshot's ${doc.id}`}`);
  }

  // The files not hashed are checked present at their size by one listing of the bodies' prefix.
  const sizes = hashed === undefined ? null : await sizesUnder(target.r2, `${BODIES}uploads/`);
  const files = await pool(snapshot.files, 8, async (file): Promise<string | null> => {
    const doc = JSON.parse(file.line) as { sha256: string; size: number };
    if (sizes !== null && !hashed!.has(file.id)) {
      const size = sizes.get(bodyKey(file.id));
      return size === doc.size ? null : `_storage ${file.id}: ${size === undefined ? "no object on R2" : `${size} bytes on R2, the snapshot's ${doc.size}`}`;
    }
    const object = await target.r2.get(bodyKey(file.id));
    if (object === null) return `_storage ${file.id}: no object on R2`;
    const bytes = await object.arrayBuffer();
    const [onR2, inSnapshot] = await Promise.all([sha256(bytes), sha256(readFileSync(file.blob))]);
    return onR2 !== doc.sha256 || inSnapshot !== doc.sha256 || bytes.byteLength !== doc.size ? `_storage ${file.id}: R2's bytes differ (sha256 ${onR2}, size ${bytes.byteLength}; the snapshot's ${doc.sha256}, ${doc.size})` : null;
  });
  for (const problem of files) if (problem !== null) out.push(problem);
  return out;
}

const option = (name: string) => {
  const at = process.argv.indexOf(name);
  return at >= 0 ? process.argv[at + 1] : undefined;
};

if (import.meta.main) {
  const from = option("--from") as Environment | undefined;
  const given = option("--snapshot");
  const persist = option("--persist-to");
  if ((from === undefined) === (given === undefined)) throw new Error("Say --from dev|prod (exported now, read only) or --snapshot <unzipped export>.");
  const work = mkdtempSync(join(tmpdir(), "edit-d1-load-"));
  const started = Date.now();
  const snapshot = from !== undefined ? exportOf(from, work) : readSnapshot(given as string);
  console.log(`Snapshot: ${snapshot.dir} (${[...snapshot.tables.values()].reduce((sum, lines) => sum + lines.length, 0)} documents, ${snapshot.files.length} files).`);
  const to = option("--to") as RemoteEnvironment | undefined;
  if (to !== undefined && to !== "dev") throw new Error("--to takes dev only: prod's D1 is filled at the switch.");
  const target = to !== undefined ? await remoteTarget(to) : await local(persist === undefined ? {} : { persistTo: persist });
  try {
    const counts = await load(snapshot, target);
    console.log(`Loaded in ${((Date.now() - started) / 1000).toFixed(1)} s: ${Object.entries(counts).filter(([, n]) => n > 0).map(([name, n]) => `${name} ${n}`).join(", ")}.`);
    const differences = await diff(snapshot, target);
    if (differences.length > 0) {
      console.error(`The diff isn't empty (${differences.length}):\n  ${differences.slice(0, 60).join("\n  ")}`);
      process.exitCode = 1;
    } else console.log("Diff: empty (every row field by field, every table number, every file by SHA-256 and size).");
    // Asked locally (a call each, thousands): a deployed copy is the same rows, which the diff has just shown.
    const ids = to === undefined ? await checkIdentifiers(snapshot, target) : null;
    if (ids === null) console.log("Identifiers: asked on a local load of the same snapshot, not here.");
    else if (ids.problems.length > 0) {
      console.error(`Identifiers that didn't survive (${ids.problems.length}):\n  ${ids.problems.slice(0, 60).join("\n  ")}`);
      process.exitCode = 1;
    } else console.log(`Identifiers: every one found again (${Object.entries(ids.counts).map(([name, n]) => `${name} ${n}`).join(", ")}).`);
    if (persist !== undefined) console.log(`Kept in ${persist} (wrangler … --local --persist-to ${persist}).`);
  } finally {
    await target.dispose();
    // An export holds people's data: it never outlives the run that made it.
    if (from !== undefined) rmSync(work, { recursive: true, force: true });
  }
}
