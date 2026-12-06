import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { bodyKey } from "../../apps/relay/src/db/bodies";
import type { D1 } from "../../apps/relay/src/db/d1";
import { local } from "../../apps/relay/src/db/local";
import { lineDifferences, lineOf, SCHEMA } from "../../apps/relay/src/db/rows";
import { allRows, pool, type Target } from "./load";
import { readSnapshot, sha256, type Snapshot } from "./snapshot";

/**
 * The way back (D1_REWRITE.md, "The way back"): D1, the Machines object's
 * tables and the bodies on R2, as a Convex import, every id, `_creationTime`,
 * table number and number type as Convex had them (accounts' mamagi-copy.ts:
 * lines as a snapshot writes them, never a JSON round trip).
 *
 *   bun scripts/d1/reverse.ts --persist-to <dir> --from log|tables --out <zip> [--check <snapshot dir>]
 *
 * Two sources, which must agree:
 * - `log`: the change log (`_changes`, in `seq` order from empty: every
 *   write since the load, the load included), replayed. What survives a lost
 *   table, or the database as it was at any `seq` (`--until <seq>`).
 * - `tables`: the tables as they are now, a full coordinated export.
 *
 * `--check` compares the result with a snapshot (the load's, before anything
 * else was written): it must be the same, field by field and file by file.
 * Importing it (`npx convex import --replace`) goes only into a disposable
 * deployment, never prod's: that's the way back's proof, step 5 of the plan.
 */

export type Export = {
  tables: Map<string, string[]>;
  numbers: string[];
  files: { line: string; id: string; bytes: Uint8Array; contentType: string | null }[];
};

const homeOf = (target: Target, name: string): D1 => (SCHEMA.tables[name].home === "machines" ? target.machines : target.db);

async function numbersOf(db: D1): Promise<string[]> {
  const rows = (await db.prepare('SELECT "name", "number", "raw" FROM "_tables" ORDER BY "number"').all<{ name: string; number: number; raw: string | null }>()).results;
  // `_storage` is a system table: a snapshot never lists it.
  return rows.filter((row) => row.name !== "_storage").map((row) => row.raw ?? JSON.stringify({ name: row.name, id: row.number }));
}

/**
 * Each body's bytes read once per bucket: its key is opaque and its object never rewritten (bodies.ts), so the log's
 * replay and the tables' export share one read (rehearsal 1, Dec 6: each read twice, one at a time, 4.5 minutes of
 * the way back's 6 frozen).
 */
const read = new WeakMap<object, Map<string, Promise<Uint8Array | null>>>();

async function filesOf(target: Target, rows: Record<string, unknown>[]): Promise<Export["files"]> {
  let held = read.get(target.r2);
  if (held === undefined) read.set(target.r2, (held = new Map()));
  const bytesOf = (key: string) => {
    let got = held.get(key);
    if (got === undefined) {
      got = target.r2.get(key).then(async (object) => (object === null ? null : new Uint8Array(await object.arrayBuffer())));
      held.set(key, got);
      got.catch(() => held.delete(key));
    }
    return got;
  };
  return pool(rows, 8, async (row) => {
    const id = String(row._id);
    const bytes = await bytesOf(String(row.key ?? bodyKey(id)));
    if (bytes === null) throw new Error(`Stored file ${id}: no object on R2.`);
    return { line: lineOf("_storage", row), id, bytes, contentType: (row.contentType as string | null) ?? null };
  });
}

/** The tables as they are now. */
export async function fromTables(target: Target): Promise<Export> {
  const tables = new Map<string, string[]>();
  // A page at a time (a deployed D1's answer to one query is bounded; prod's footage is ~21,000 rows), four tables at once.
  const byTime = (rows: Record<string, unknown>[]) => rows.sort((a, b) => Number(a._creationTime) - Number(b._creationTime));
  const names = Object.keys(SCHEMA.tables).filter((name) => name !== "_storage");
  const lines = await pool(names, 4, async (name) => byTime(await allRows(homeOf(target, name), name)).map((row) => lineOf(name, row)));
  names.forEach((name, at) => tables.set(name, lines[at]));
  const stored = byTime(await allRows(target.db, "_storage"));
  return { tables, numbers: await numbersOf(target.db), files: await filesOf(target, stored) };
}

/** The change log replayed from empty (up to `until`, a `seq`, when given: D1's; the Machines object's whole). */
export async function fromLog(target: Target, until = Number.MAX_SAFE_INTEGER): Promise<Export> {
  const state = new Map<string, Map<string, Record<string, unknown>>>();
  for (const [db, limit] of [[target.db, until], [target.machines, Number.MAX_SAFE_INTEGER]] as const) {
    for (let after = 0; ; ) {
      const page = (await db.prepare('SELECT "seq", "tbl", "rowId", "op", "row" FROM "_changes" WHERE "seq" > ? AND "seq" <= ? ORDER BY "seq" LIMIT 500').bind(after, limit).all<{ seq: number; tbl: string; rowId: string; op: string; row: string | null }>()).results;
      if (page.length === 0) break;
      for (const change of page) {
        let rows = state.get(change.tbl);
        if (rows === undefined) state.set(change.tbl, (rows = new Map()));
        if (change.op === "delete") rows.delete(change.rowId);
        else rows.set(change.rowId, JSON.parse(change.row ?? "null") as Record<string, unknown>);
      }
      after = page[page.length - 1].seq;
    }
  }
  const byTime = (rows: Map<string, Record<string, unknown>> | undefined) => [...(rows?.values() ?? [])].sort((a, b) => Number(a._creationTime) - Number(b._creationTime));
  const tables = new Map<string, string[]>();
  for (const name of Object.keys(SCHEMA.tables)) if (name !== "_storage") tables.set(name, byTime(state.get(name)).map((row) => lineOf(name, row)));
  return { tables, numbers: await numbersOf(target.db), files: await filesOf(target, byTime(state.get("_storage"))) };
}

const EXTENSIONS: Record<string, string> = { "application/json": "json" };

/** The export as `npx convex import` takes a snapshot: a folder per table, `_tables`, `_storage` with each file's bytes; zipped to `out`. */
export function writeImport(exp: Export, out: string): void {
  const dir = mkdtempSync(join(tmpdir(), "edit-d1-reverse-"));
  try {
    const write = (name: string, lines: string[]) => {
      mkdirSync(join(dir, name), { recursive: true, mode: 0o700 });
      writeFileSync(join(dir, name, "documents.jsonl"), lines.map((line) => `${line}\n`).join(""));
    };
    write("_tables", exp.numbers);
    for (const [name, lines] of exp.tables) if (lines.length > 0) write(name, lines);
    write("_storage", exp.files.map((file) => file.line));
    for (const file of exp.files) writeFileSync(join(dir, "_storage", `${file.id}.${EXTENSIONS[file.contentType ?? ""] ?? "blob"}`), file.bytes);
    rmSync(out, { force: true });
    const zip = spawnSync("zip", ["-q", "-r", out, "."], { cwd: dir, encoding: "utf8" });
    if (zip.status !== 0) throw new Error(`zip failed: ${zip.stderr}`);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

/** Every difference between a snapshot and an export of the way back (empty: the same). */
export async function compare(snapshot: Snapshot, exp: Export): Promise<string[]> {
  const out: string[] = [];
  const same = (name: string, theirs: string[], ours: string[]) => {
    const mine = new Map(ours.map((line) => [(JSON.parse(line) as { _id: string })._id, line]));
    for (const line of theirs) {
      const id = (JSON.parse(line) as { _id: string })._id;
      const twin = mine.get(id);
      if (twin === undefined) out.push(`${name} ${id}: not in the way back`);
      else for (const difference of lineDifferences(line, twin)) out.push(`${name} ${id} ${difference}`);
      mine.delete(id);
    }
    for (const id of mine.keys()) out.push(`${name} ${id}: only in the way back`);
  };
  for (const [name, lines] of snapshot.tables) same(name, lines, exp.tables.get(name) ?? []);
  same("_storage", snapshot.files.map((file) => file.line), exp.files.map((file) => file.line));
  const numbers = new Set(exp.numbers);
  for (const line of snapshot.numbers) if (!numbers.has(line)) out.push(`_tables: ${line} not in the way back`);
  if (exp.numbers.length !== snapshot.numbers.length) out.push(`_tables: ${exp.numbers.length} in the way back, ${snapshot.numbers.length} in the snapshot`);
  const bytes = new Map(exp.files.map((file) => [file.id, file.bytes]));
  for (const file of snapshot.files) {
    const ours = bytes.get(file.id);
    if (ours !== undefined && (await sha256(ours)) !== (JSON.parse(file.line) as { sha256: string }).sha256) out.push(`_storage ${file.id}: the way back's bytes differ`);
  }
  return out;
}

const option = (name: string) => {
  const at = process.argv.indexOf(name);
  return at >= 0 ? process.argv[at + 1] : undefined;
};

if (import.meta.main) {
  const persist = option("--persist-to");
  const from = option("--from");
  const out = option("--out");
  const check = option("--check");
  const until = option("--until");
  if (persist === undefined || (from !== "log" && from !== "tables") || (out === undefined && check === undefined)) throw new Error("Say --persist-to <dir> --from log|tables, and --out <zip> and/or --check <snapshot dir>.");
  const target = await local({ persistTo: persist });
  try {
    const exp = from === "log" ? await fromLog(target, until === undefined ? undefined : Number(until)) : await fromTables(target);
    console.log(`From the ${from === "log" ? "change log" : "tables"}: ${[...exp.tables.values()].reduce((sum, lines) => sum + lines.length, 0)} documents, ${exp.files.length} files, ${exp.numbers.length} table numbers.`);
    if (out !== undefined) {
      writeImport(exp, out);
      console.log(`Wrote ${out} (npx convex import --replace takes it: only into a disposable deployment).`);
    }
    if (check !== undefined) {
      const differences = await compare(readSnapshot(check), exp);
      if (differences.length > 0) {
        console.error(`Not the snapshot (${differences.length}):\n  ${differences.slice(0, 60).join("\n  ")}`);
        process.exitCode = 1;
      } else console.log("The same as the snapshot: every document field by field (number types included), every table number, every file by SHA-256.");
    }
  } finally {
    await target.dispose();
  }
}
