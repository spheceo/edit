import { differences, finite, float, read, stringify, type Value } from "./cjson";
import schemaJson from "./convex-schema.json";

/**
 * A Convex document and its D1 row, each way (D1_REWRITE.md): the loader's
 * copy, its diff, the change log's replay and the way back all go through
 * here, by convex-schema.json (scripts/d1/schema.ts), so they can't disagree.
 *
 * Into a row: a typed column takes the field's value, a JSON column the
 * field's text exactly as the snapshot wrote it (cjson.ts). Out of a row: a
 * line as a snapshot writes one, each number by its Convex type (a `number`
 * a float64, an `int64` without a point), JSON columns spliced in as kept.
 */

export type Doc = Record<string, unknown> & { _id: string; _creationTime: number };
export type Kind = "text" | "real" | "integer" | "boolean" | "json";
export type Column = { name: string; kind: Kind; nullable: boolean };
export type Table = { home: "d1" | "machines"; fields: Record<string, { optional: boolean }>; columns: Column[]; extra: Column[]; indexes: { name: string; fields: string[] }[] };
export type Sql = string | number | null;

export const SCHEMA = schemaJson as unknown as { source: string; tables: Record<string, Table> };

export function tableOf(name: string): Table {
  const table = SCHEMA.tables[name];
  if (table === undefined) throw new Error(`No table ${name} in convex-schema.json.`);
  return table;
}

// Table descriptors are immutable. Derive their ordered columns and field lookup only once.
type Layout = { fields: Column[]; all: Column[]; byName: Map<string, Column> };
const layouts = new WeakMap<Table, Layout>();

function layout(table: Table): Layout {
  const cached = layouts.get(table);
  if (cached) return cached;
  const fields: Column[] = [{ name: "_id", kind: "text", nullable: false }, { name: "_creationTime", kind: "real", nullable: false }, ...table.columns];
  const all = [...fields, ...table.extra];
  const result = { fields, all, byName: new Map(all.map((column) => [column.name, column])) };
  layouts.set(table, result);
  return result;
}

export const columnsOf = (table: Table): readonly Column[] => layout(table).all;

/** A snapshot's document line as a row of `name` (D1's own columns null), and anything that wouldn't come back the same. */
export function rowOf(name: string, line: string): { row: Record<string, Sql>; problems: string[] } {
  const table = tableOf(name);
  const doc = read(line);
  if (doc.t !== "object") throw new Error("A document line is an object.");
  const problems: string[] = [];
  const row: Record<string, Sql> = {};
  const { all, byName } = layout(table);
  for (const column of all) {
    const value = doc.v.get(column.name);
    if (table.extra.includes(column)) {
      row[column.name] = null;
      continue;
    }
    if (value === undefined) {
      if (column.name.startsWith("_") || !table.fields[column.name]?.optional) problems.push(`${column.name}: missing`);
      row[column.name] = null;
      continue;
    }
    if (column.kind === "json") {
      row[column.name] = line.slice(value.start, value.end);
      continue;
    }
    if (value.t === "null") {
      if (!column.nullable) problems.push(`${column.name}: null`);
      row[column.name] = null;
      continue;
    }
    const wanted = column.kind === "text" ? "string" : column.kind === "real" ? "float" : column.kind === "integer" ? "int" : "boolean";
    if (value.t !== wanted) problems.push(`${column.name}: ${value.t}, the schema says ${wanted}`);
    row[column.name] = value.t === "boolean" ? (value.v ? 1 : 0) : value.t === "string" || value.t === "float" || value.t === "int" ? value.v : null;
  }
  for (const key of doc.v.keys()) if (!byName.has(key)) problems.push(`${key}: not in the schema`);
  return { row, problems };
}

type ReadMode = "selected" | "full" | "strict";

// An absent optional field disappears. A required JSON null must have the literal text "null".
function omitEmpty(name: string, table: Table, column: Column, id: unknown, mode: ReadMode): boolean {
  if (table.fields[column.name]?.optional) return true;
  if (mode !== "strict") return mode === "selected" && column.name.startsWith("_");
  if (column.nullable && column.kind !== "json") return false;
  throw new Error(`${name} ${String(id)}: ${column.name} is empty and can't be.`);
}

/** A row of `name` (as D1 gives it back) as a snapshot's document line: Convex's fields only. */
export function lineOf(name: string, row: Record<string, unknown>): string {
  const table = tableOf(name);
  const parts: string[] = [];
  for (const column of layout(table).fields) {
    const value = row[column.name];
    if (value === null || value === undefined) {
      if (!omitEmpty(name, table, column, row._id, "strict")) parts.push(`${JSON.stringify(column.name)}:null`);
      continue;
    }
    let text: string;
    if (column.kind === "json") text = String(value);
    else if (column.kind === "real") text = float(Number(value));
    else if (column.kind === "integer") text = BigInt(value as number).toString();
    else if (column.kind === "boolean") text = value === true || value === 1 ? "true" : "false";
    else text = JSON.stringify(String(value));
    parts.push(`${JSON.stringify(column.name)}:${text}`);
  }
  return `{${parts.join(",")}}`;
}

/** Where a row's line differs from the snapshot's (empty: the same, number types included). */
export function lineDifferences(snapshot: string, ours: string): string[] {
  let a: Value;
  let b: Value;
  try {
    a = read(snapshot);
    b = read(ours);
  } catch (error) {
    return [`unreadable: ${error instanceof Error ? error.message : String(error)}`];
  }
  return differences(a, b);
}

/** `INSERT` of a whole row of `name`: the statement and its values, in column order. */
export function insertOf(name: string, row: Record<string, Sql>): { sql: string; values: Sql[] } {
  const columns = columnsOf(tableOf(name));
  return {
    sql: `INSERT INTO "${name}" (${columns.map((column) => `"${column.name}"`).join(", ")}) VALUES (${columns.map(() => "?").join(", ")})`,
    values: columns.map((column) => row[column.name] ?? null),
  };
}

// ---------------------------------------------------------------- a port's reads and writes

/** Selected columns stay partial. Full reads fill missing fields, strict reads enforce the snapshot contract. */
export function docOf(name: string, row: Record<string, unknown>, mode: ReadMode = "selected"): Record<string, unknown> {
  const table = tableOf(name);
  const out: Record<string, unknown> = {};
  for (const column of layout(table).fields) {
    const { name: key, kind } = column;
    if (mode === "selected" && !(key in row)) continue;
    const value = row[key];
    if (value === null || value === undefined) {
      if (omitEmpty(name, table, column, row._id, mode)) continue;
      out[key] = null;
    } else if (kind === "json") out[key] = JSON.parse(String(value));
    else if (kind === "boolean") out[key] = value === 1 || value === true;
    else if (mode !== "strict") out[key] = value;
    else if (kind === "real") out[key] = finite(Number(value));
    else if (kind === "integer") out[key] = Number(BigInt(value as number));
    else out[key] = String(value);
  }
  return out;
}

/** Decode a complete row directly, reserving lossless snapshot text for export and replay. */
export const checkedDoc = <T = Doc>(table: string, row: Record<string, unknown>): T => docOf(table, row, "strict") as T;

/** A field's value as its column keeps it: undefined (absent, or removed by a patch) is NULL; JSON as Convex-JSON text. */
export function sqlOf(column: Column, value: unknown): Sql {
  if (value === undefined) return null;
  if (column.kind === "json") return stringify(value);
  if (value === null) return null;
  if (column.kind === "boolean") return value ? 1 : 0;
  return value as Sql;
}

export const columnOf = (name: string, field: string): Column => {
  const column = layout(tableOf(name)).byName.get(field);
  if (column === undefined || field.startsWith("_")) throw new Error(`${name} has no field ${field}.`);
  return column;
};

/** `INSERT` of a new document of `name` (its `_id` and `_creationTime` given): the statement and its values. */
export function insertDocOf(name: string, doc: Record<string, unknown>): { sql: string; values: Sql[] } {
  const row: Record<string, Sql> = {};
  for (const column of columnsOf(tableOf(name))) row[column.name] = sqlOf(column, doc[column.name]);
  return insertOf(name, row);
}

/**
 * `INSERT` of a new document of `name` unless a row already has its `key`
 * (the public id a Convex mutation looked up with `.unique()` and found none):
 * it changes nothing when another write made that row first, which the port
 * reads as "read again" (port-kit.ts `retried`).
 */
export function insertUnlessOf(name: string, doc: Record<string, unknown>, key: string): { sql: string; values: Sql[] } {
  const { sql, values } = insertDocOf(name, doc);
  const at = sql.indexOf(" VALUES (");
  return { sql: `${sql.slice(0, at)} SELECT ${sql.slice(at + " VALUES (".length, -1)} WHERE NOT EXISTS (SELECT 1 FROM "${name}" WHERE "${key}" = ?)`, values: [...values, sqlOf(columnOf(name, key), doc[key])] };
}

/** Convex's `patch` as the SET of an `UPDATE` of `name`: each field given set, one given as undefined removed. */
export function patchOf(name: string, fields: Record<string, unknown>): { set: string; values: Sql[] } {
  const names = Object.keys(fields);
  return { set: names.map((field) => `"${field}" = ?`).join(", "), values: names.map((field) => sqlOf(columnOf(name, field), fields[field])) };
}
